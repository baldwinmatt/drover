//! Hub daemon: owns `state.json` and the Herdr observer, and serves a
//! line-delimited JSON protocol on a Unix socket (mode 0600).

use crate::herdr::{HerdrClient, HerdrError, Pane};
use crate::state::{Project, Run, RunStatus, Store, Workstream};
use crate::verify::{unchecked, verify, Verification};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Overview,
    CreateProject {
        name: String,
    },
    CreateWorkstream {
        project_id: String,
        name: String,
    },
    Panes,
    /// Launch a Claude Code run into a workstream.
    LaunchRun {
        workstream_id: String,
        cwd: String,
    },
    Runs,
    /// Adopt an already running Claude Code pane into a workstream.
    AdoptPane {
        workstream_id: String,
        pane_id: String,
    },
    /// Focus a run's pane in Herdr, only while the pane is still verified.
    FocusRun {
        run_id: String,
    },
}

/// A run with its live verification, as shown to the owner.
#[derive(Debug, Serialize, Deserialize)]
pub struct RunView {
    #[serde(flatten)]
    pub run: Run,
    pub verification: Verification,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Response {
    Err {
        ok: bool,
        error: String,
    },
    Overview {
        ok: bool,
        herdr_session: String,
        projects: Vec<Project>,
        workstreams: Vec<Workstream>,
    },
    Run {
        ok: bool,
        run: Run,
    },
    RunView {
        ok: bool,
        run: RunView,
    },
    Runs {
        ok: bool,
        runs: Vec<RunView>,
    },
    Project {
        ok: bool,
        project: Project,
    },
    Workstream {
        ok: bool,
        workstream: Workstream,
    },
    Panes {
        ok: bool,
        herdr_session: String,
        panes: Option<Vec<Pane>>,
        error: Option<HerdrError>,
    },
}

/// How long Herdr gets to report the started agent as ready.
const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

struct Hub {
    store: Mutex<Store>,
    herdr: HerdrClient,
}

impl Hub {
    /// Validate, record the run as `launching`, and finish the launch in the
    /// background so the owner sees progress.
    fn launch(self: &Arc<Self>, workstream_id: &str, cwd: &str) -> Result<Run> {
        if !self.store.lock().unwrap().has_workstream(workstream_id) {
            anyhow::bail!("unknown workstream {workstream_id}");
        }
        let cwd = cwd.trim();
        if !Path::new(cwd).is_absolute() {
            anyhow::bail!("working directory must be an absolute path");
        }
        if !Path::new(cwd).is_dir() {
            anyhow::bail!("working directory does not exist on this host: {cwd}");
        }
        let run = self.store.lock().unwrap().create_run(
            workstream_id,
            "claude",
            cwd,
            &self.herdr.session,
        )?;
        let hub = self.clone();
        let task_run = run.clone();
        tokio::spawn(async move {
            // A panic must not leave the run `launching` until the next restart.
            let id = task_run.id.clone();
            let h = hub.clone();
            if tokio::spawn(async move { h.finish_launch(task_run).await })
                .await
                .is_err()
            {
                hub.set(&id, |r| {
                    r.status = RunStatus::Unknown;
                    r.detail = "Launch outcome unknown: the launch task crashed".into();
                });
            }
        });
        Ok(run)
    }

    /// Adopt the live pane `pane_id`. Only a pane that Herdr reports as a
    /// Claude Code agent with a terminal ID can be tied to a run later.
    async fn adopt(&self, workstream_id: &str, pane_id: &str) -> Result<Run> {
        if !self.store.lock().unwrap().has_workstream(workstream_id) {
            anyhow::bail!("unknown workstream {workstream_id}");
        }
        let panes = self
            .herdr
            .panes()
            .await
            .map_err(|e| anyhow::anyhow!("Herdr unavailable: {}", e.message))?;
        let pane = panes
            .iter()
            .find(|p| p.pane_id == pane_id)
            .with_context(|| format!("pane {pane_id} does not exist in this Herdr session"))?;
        match pane.agent.as_deref() {
            Some("claude") => {}
            Some(other) => {
                anyhow::bail!("pane {pane_id} runs {other}; only Claude Code can be adopted")
            }
            None => anyhow::bail!("pane {pane_id} is not running a recognised agent CLI"),
        }
        if pane.terminal_id.is_none() {
            anyhow::bail!(
                "Herdr did not report a terminal ID for {pane_id}, so it cannot be verified"
            );
        }
        // One lock across the duplicate check and the insert.
        let mut store = self.store.lock().unwrap();
        let tracked = store.data.runs.iter().find(|r| {
            r.status == RunStatus::Running
                && r.pane_id.as_deref() == Some(pane_id)
                && r.terminal_id == pane.terminal_id
                && (r.agent_session.is_none()
                    || pane.agent_session.is_none()
                    || r.agent_session == pane.agent_session)
        });
        if let Some(r) = tracked {
            anyhow::bail!("pane {pane_id} is already tracked as {}", r.id);
        }
        store.adopt_run(workstream_id, "claude", &self.herdr.session, pane)
    }

    async fn run_views(&self) -> Vec<RunView> {
        let runs = self.store.lock().unwrap().data.runs.clone();
        let panes = self.herdr.panes().await;
        runs.into_iter()
            .map(|run| {
                let verification = match &panes {
                    Ok(p) => verify(&run, p),
                    Err(e) => unchecked(&format!("Herdr unavailable: {}", e.message)),
                };
                RunView { run, verification }
            })
            .collect()
    }

    /// Re-verify against a fresh snapshot, then focus. A stale or reused pane
    /// never receives the action.
    async fn focus(&self, run_id: &str) -> Result<RunView> {
        let run = self
            .store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .find(|r| r.id == run_id)
            .cloned()
            .with_context(|| format!("unknown run {run_id}"))?;
        let panes = self
            .herdr
            .panes()
            .await
            .map_err(|e| anyhow::anyhow!("Herdr unavailable: {}", e.message))?;
        let verification = verify(&run, &panes);
        if !verification.controls.iter().any(|c| c == "focus") {
            anyhow::bail!("refused: {} ({})", verification.reason, run.id);
        }
        let pane = run.pane_id.as_deref().unwrap_or_default();
        self.herdr
            .focus_pane(pane)
            .await
            .map_err(|e| anyhow::anyhow!("Herdr could not focus the pane: {}", e.message))?;
        Ok(RunView { run, verification })
    }

    fn set(&self, id: &str, f: impl FnOnce(&mut Run)) {
        // A poisoned lock still guards consistent data: runs are updated whole.
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = store.update_run(id, f) {
            eprintln!("could not save run {id}: {e:#}");
        }
    }

    async fn finish_launch(&self, run: Run) {
        let fail = |detail: String| {
            self.set(&run.id, |r| {
                r.status = RunStatus::Failed;
                r.detail = detail;
            })
        };
        let workspace = match self.herdr.panes().await {
            Ok(p) => p.into_iter().find_map(|p| p.workspace_id),
            Err(e) => return fail(format!("Herdr unavailable: {}", e.message)),
        };
        let Some(workspace) = workspace else {
            return fail("the Herdr session has no workspace to launch into".into());
        };
        let label = format!("claude {}", run.id);
        let tab = match self.herdr.create_tab(&workspace, &run.cwd, &label).await {
            Ok(t) => t,
            // Creating the tab is the only step before the agent starts, so
            // a failure of it is a confirmed non-launch.
            Err(e) if e.kind == "timeout" => {
                // The tab may exist. Look it up by label so the owner can find it.
                let found = self.herdr.find_tab_pane(&label).await.ok().flatten();
                return self.set(&run.id, |r| {
                    r.status = RunStatus::Unknown;
                    r.detail = format!("Launch outcome unknown: {}", e.message);
                    if let Some(t) = found {
                        r.pane_id = Some(t.pane_id);
                        r.terminal_id = t.terminal_id;
                    }
                });
            }
            Err(e) => return fail(e.message),
        };
        self.set(&run.id, |r| {
            r.pane_id = Some(tab.pane_id.clone());
            r.terminal_id = tab.terminal_id.clone();
            r.detail = "Starting Claude Code".into();
        });
        match self
            .herdr
            .start_agent(&run.id, "claude", &tab.pane_id, READY_TIMEOUT)
            .await
        {
            Ok(()) => self.set(&run.id, |r| {
                r.status = RunStatus::Running;
                r.detail = "Claude Code is ready".into();
            }),
            // Herdr may have started the agent before reporting the error.
            Err(e) => self.set(&run.id, |r| {
                r.status = RunStatus::Unknown;
                r.detail = format!("Launch outcome unknown: {}", e.message);
            }),
        }
    }

    async fn handle(self: &Arc<Self>, req: Request) -> Response {
        let err = |e: anyhow::Error| Response::Err {
            ok: false,
            error: e.to_string(),
        };
        match req {
            Request::Overview => {
                let s = self.store.lock().unwrap();
                Response::Overview {
                    ok: true,
                    herdr_session: self.herdr.session.clone(),
                    projects: s.data.projects.clone(),
                    workstreams: s.data.workstreams.clone(),
                }
            }
            Request::CreateProject { name } => {
                match self.store.lock().unwrap().create_project(&name) {
                    Ok(project) => Response::Project { ok: true, project },
                    Err(e) => err(e),
                }
            }
            Request::CreateWorkstream { project_id, name } => {
                match self
                    .store
                    .lock()
                    .unwrap()
                    .create_workstream(&project_id, &name)
                {
                    Ok(workstream) => Response::Workstream {
                        ok: true,
                        workstream,
                    },
                    Err(e) => err(e),
                }
            }
            Request::LaunchRun { workstream_id, cwd } => match self.launch(&workstream_id, &cwd) {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::Runs => Response::Runs {
                ok: true,
                runs: self.run_views().await,
            },
            Request::AdoptPane {
                workstream_id,
                pane_id,
            } => match self.adopt(&workstream_id, &pane_id).await {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::FocusRun { run_id } => match self.focus(&run_id).await {
                Ok(v) => Response::RunView { ok: true, run: v },
                Err(e) => err(e),
            },
            Request::Panes => {
                let (panes, error) = match self.herdr.panes().await {
                    Ok(p) => (Some(p), None),
                    Err(e) => (None, Some(e)),
                };
                Response::Panes {
                    ok: true,
                    herdr_session: self.herdr.session.clone(),
                    panes,
                    error,
                }
            }
        }
    }
}

/// Longest accepted request line, in bytes, including the newline.
const MAX_LINE: u64 = 1 << 20;

async fn reply(w: &mut tokio::net::unix::OwnedWriteHalf, resp: &Response) -> Result<()> {
    let mut out = serde_json::to_vec(resp)?;
    out.push(b'\n');
    w.write_all(&out).await?;
    Ok(())
}

async fn serve_conn(hub: Arc<Hub>, stream: UnixStream) -> Result<()> {
    let (r, mut w) = stream.into_split();
    let mut r = BufReader::new(r);
    let mut buf = Vec::new();
    loop {
        // The limit applies to each line, not to the connection as a whole.
        buf.clear();
        let n = (&mut r)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut buf)
            .await?;
        if n == 0 {
            return Ok(());
        }
        if buf.len() as u64 > MAX_LINE {
            let resp = Response::Err {
                ok: false,
                error: format!("request line exceeds {MAX_LINE} bytes"),
            };
            reply(&mut w, &resp).await?;
            return Ok(());
        }
        let resp = match serde_json::from_slice::<Request>(&buf) {
            Ok(req) => hub.handle(req).await,
            Err(e) => Response::Err {
                ok: false,
                error: format!("bad request: {e}"),
            },
        };
        reply(&mut w, &resp).await?;
    }
}

/// Serve on an already-bound listener until the task is dropped.
pub async fn run(listener: UnixListener, store: Store, herdr: HerdrClient) -> Result<()> {
    let hub = Arc::new(Hub {
        store: Mutex::new(store),
        herdr,
    });
    loop {
        let (stream, _) = listener.accept().await?;
        let hub = hub.clone();
        tokio::spawn(async move {
            if let Err(e) = serve_conn(hub, stream).await {
                eprintln!("daemon connection error: {e:#}");
            }
        });
    }
}

pub fn bind(socket: &Path) -> Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    // sockaddr_un limits: 104 bytes on macOS, 108 on Linux (including NUL).
    if socket.as_os_str().len() >= 100 {
        anyhow::bail!(
            "socket path is too long for a Unix socket ({} bytes): {}\nUse a shorter --state-dir or pass --socket with a shorter path",
            socket.as_os_str().len(),
            socket.display()
        );
    }
    if socket.exists() {
        // Refuse to steal a live socket; remove only a stale one.
        if std::os::unix::net::UnixStream::connect(socket).is_ok() {
            anyhow::bail!("a hub daemon is already listening on {}", socket.display());
        }
        std::fs::remove_file(socket)?;
    }
    let listener =
        UnixListener::bind(socket).with_context(|| format!("binding {}", socket.display()))?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// One-shot client used by the HTTP service.
pub async fn call(socket: &Path, req: &Request) -> Result<serde_json::Value> {
    let mut stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("hub daemon unreachable at {}", socket.display()))?;
    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');
    stream.write_all(&line).await?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).await?;
    serde_json::from_str(&reply).context("daemon sent invalid JSON")
}
