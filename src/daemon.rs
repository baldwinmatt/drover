//! Hub daemon: owns `state.json` and the Herdr observer, and serves a
//! line-delimited JSON protocol on a Unix socket (mode 0600).

use crate::herdr::{HerdrClient, HerdrError, Pane};
use crate::state::{Project, Store, Workstream};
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
    CreateProject { name: String },
    CreateWorkstream { project_id: String, name: String },
    Panes,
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

struct Hub {
    store: Mutex<Store>,
    herdr: HerdrClient,
}

impl Hub {
    async fn handle(&self, req: Request) -> Response {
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

async fn serve_conn(hub: Arc<Hub>, stream: UnixStream) -> Result<()> {
    let (r, mut w) = stream.into_split();
    let mut lines = BufReader::new(r.take(1 << 20)).lines();
    while let Some(line) = lines.next_line().await? {
        let resp = match serde_json::from_str::<Request>(&line) {
            Ok(req) => hub.handle(req).await,
            Err(e) => Response::Err {
                ok: false,
                error: format!("bad request: {e}"),
            },
        };
        let mut out = serde_json::to_vec(&resp)?;
        out.push(b'\n');
        w.write_all(&out).await?;
    }
    Ok(())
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
