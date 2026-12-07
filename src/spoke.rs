//! Spoke: runs on a managed remote host beside Herdr and the agent CLI. It
//! serves a line-delimited JSON protocol on a Unix socket (mode 0600) that the
//! hub reaches through an SSH relay (`drover relay`).
//!
//! The spoke forwards the Herdr operations the hub needs and journals every
//! operation that changes something (`request_id` → outcome) so that after a
//! lost connection the hub can ask what actually happened instead of guessing.

use crate::herdr::{HerdrClient, HerdrError, NewTab};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

pub const PROTOCOL: u32 = 6;
/// The oldest protocol a hub still talks to. A spoke below `PROTOCOL` keeps
/// every operation it had; the hub disables only what it lacks, by name.
pub const MIN_PROTOCOL: u32 = 5;
/// Whether a hub in this build can work with a spoke that reports `protocol`.
pub fn accepts_protocol(protocol: Option<u64>) -> bool {
    protocol.is_some_and(|p| (MIN_PROTOCOL as u64..=PROTOCOL as u64).contains(&p))
}
/// The longest workspace label the spoke will pass to Herdr.
const MAX_WORKSPACE_LABEL: usize = 512;
/// Source identity recorded by the build script; Cargo stays at its version.
pub const BUILD_LABEL: &str = env!("DROVER_BUILD_LABEL");
/// Additive features this spoke offers. Peers ignore names they do not know.
pub const CAPABILITIES: &[&str] = &[
    "hello-build",
    "hello-capabilities",
    "markview-sessions",
    "herdr-workspaces",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SpokeRequest {
    Authentication {
        selection: crate::cli_auth::Selection,
        #[serde(default)]
        force: bool,
    },
    Diagnostics {
        checkouts: Vec<String>,
    },
    Source {
        operation: crate::planning::SourceOperation,
    },
    Agent {
        token: String,
        request: Value,
    },
    PrepareRun {
        run: Box<crate::state::Run>,
    },
    RetireAgents {
        run_ids: Vec<String>,
    },
    SyncAgents {
        #[serde(default)]
        after: u64,
        acks: Vec<String>,
        answers: Vec<crate::remote_mcp::RemoteAnswer>,
    },
    PromptRun {
        request_id: String,
        run_id: String,
        pane: String,
        prompt: String,
    },
    CheckDirectory {
        path: String,
    },
    /// Identify this spoke.
    Hello,
    Panes,
    CreateTab {
        request_id: String,
        workspace: String,
        cwd: String,
        label: String,
    },
    FindTabPane {
        label: String,
    },
    /// Whether this spoke's Herdr can create labelled workspaces (PROTOCOL 6).
    WorkspaceProbe,
    /// Every workspace in this spoke's Herdr session, with its label (PROTOCOL 6).
    Workspaces,
    /// Create one background workspace, at most once per `request_id` (PROTOCOL 6).
    CreateWorkspace {
        request_id: String,
        cwd: String,
        label: String,
    },
    StartAgent {
        request_id: String,
        name: String,
        kind: String,
        pane: String,
        args: Vec<String>,
        ready_timeout_ms: u64,
    },
    ReadAgent {
        pane: String,
    },
    FocusPane {
        pane: String,
    },
    /// What the spoke recorded for an earlier `request_id`.
    Outcome {
        request_id: String,
    },
    /// Open or reuse a Markview session this spoke owns on its own host.
    MarkviewOpen {
        path: String,
        #[serde(default)]
        review: bool,
        #[serde(default)]
        port: Option<u16>,
        session_id: String,
        #[serde(default)]
        reuse: Option<Box<crate::artifacts::MarkviewSession>>,
    },
    /// Report whether a recorded Markview session is still this spoke's process.
    MarkviewCheck {
        session: Box<crate::artifacts::MarkviewSession>,
    },
    /// Stop a recorded Markview session after verifying its start identity and argv.
    MarkviewStop {
        session: Box<crate::artifacts::MarkviewSession>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpokeReply {
    pub ok: bool,
    #[serde(default)]
    pub error: Option<HerdrError>,
    #[serde(default)]
    pub data: Value,
}

impl SpokeReply {
    fn ok(data: Value) -> Self {
        Self {
            ok: true,
            error: None,
            data,
        }
    }
    fn err(e: HerdrError) -> Self {
        Self {
            ok: false,
            error: Some(e),
            data: Value::Null,
        }
    }
    fn from<T: Serialize>(r: Result<T, HerdrError>) -> Self {
        match r {
            Ok(v) => Self::ok(serde_json::to_value(v).unwrap_or(Value::Null)),
            Err(e) => Self::err(e),
        }
    }
}

/// One journaled operation. `reply` is absent while it is in flight, and
/// stays absent if the spoke died mid-operation: that outcome is ambiguous.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEntry {
    pub reply: Option<SpokeReply>,
}

struct Journal {
    path: PathBuf,
    entries: BTreeMap<String, JournalEntry>,
}

impl Journal {
    fn open(path: PathBuf) -> Result<Self> {
        let entries = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)
                .with_context(|| format!("{} is not a valid journal", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Ok(Self { path, entries })
    }

    fn save(&self) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = self.path.with_extension("json.tmp");
        // The journal names working directories, panes and agent sessions;
        // like every other spoke state file it is private to the owner.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        // A leftover temp file keeps its old mode; mode() applies on creation only.
        f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;

        f.write_all(&serde_json::to_vec_pretty(&self.entries)?)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &self.path)?;
        drop(f);
        crate::sync_parent(&self.path)
    }
}

pub struct Spoke {
    authentication: crate::cli_auth::Cache,
    pub spoke_id: String,
    _state_lock: std::fs::File,
    herdr: HerdrClient,
    journal: Mutex<Journal>,
    pub remote_mcp: Arc<crate::remote_mcp::RemoteMcp>,
    state_dir: PathBuf,
}

/// Load the spoke's persistent ID from `dir/spoke-id`, creating it once.
pub fn load_or_create_id(dir: &Path) -> Result<String> {
    let path = dir.join("spoke-id");
    // Mint a new identity only when none exists. An unreadable or non-UTF-8
    // file is an existing identity we cannot read; replacing it would orphan
    // every run pinned to the old ID.
    match std::fs::read_to_string(&path) {
        Ok(t) => {
            let t = t.trim().to_string();
            if !t.is_empty() {
                return Ok(t);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| {
                format!(
                    "reading spoke identity {}; fix its permissions or restore it (replacing it would orphan runs pinned to the old ID)",
                    path.display()
                )
            })
        }
    }
    let id = format!("spoke_{}", crate::random_hex(8));
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    writeln!(file, "{id}")?;
    file.sync_all()
        .with_context(|| format!("syncing spoke identity {}", tmp.display()))?;
    std::fs::rename(&tmp, &path)?;
    drop(file);
    // The identity file exists now; a retry reuses it.
    crate::sync_landed_parent(&path)?;
    Ok(id)
}

impl Spoke {
    pub fn open(dir: &Path, herdr: HerdrClient) -> Result<Self> {
        Self::open_with_socket(dir, herdr, &dir.join("spoke.sock"))
    }
    pub fn open_with_socket(dir: &Path, herdr: HerdrClient, socket: &Path) -> Result<Self> {
        Self::open_with_state_lock(dir, herdr, socket, Self::lock_state(dir)?)
    }

    pub fn lock_state(dir: &Path) -> Result<std::fs::File> {
        crate::daemon::lock_state_directory(dir, crate::state::SPOKE_LOCK, "spoke")
    }

    pub fn open_with_state_lock(
        dir: &Path,
        herdr: HerdrClient,
        socket: &Path,
        state_lock: std::fs::File,
    ) -> Result<Self> {
        Ok(Self {
            state_dir: dir.to_path_buf(),
            _state_lock: state_lock,
            authentication: Default::default(),
            spoke_id: load_or_create_id(dir)?,
            herdr: herdr.clone(),
            journal: Mutex::new(Journal::open(dir.join("journal.json"))?),
            remote_mcp: Arc::new(crate::remote_mcp::RemoteMcp::open(
                dir,
                socket,
                herdr.clone(),
            )?),
        })
    }

    /// Run a state-changing operation at most once per `request_id`.
    async fn once<F, Fut>(&self, request_id: &str, f: F) -> SpokeReply
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = SpokeReply>,
    {
        {
            let mut j = self.journal.lock().unwrap();
            if let Some(e) = j.entries.get(request_id) {
                return match &e.reply {
                    Some(r) => r.clone(),
                    None => SpokeReply::err(HerdrError {
                        kind: "ambiguous".into(),
                        message: format!(
                            "request {request_id} was already started and has no recorded outcome"
                        ),
                    }),
                };
            }
            j.entries
                .insert(request_id.to_string(), JournalEntry { reply: None });
            if let Err(e) = j.save() {
                j.entries.remove(request_id);
                return SpokeReply::err(HerdrError {
                    kind: "unavailable".into(),
                    message: format!("could not journal the request, so it was not run: {e:#}"),
                });
            }
        }
        let reply = f().await;
        let mut j = self.journal.lock().unwrap();
        j.entries.insert(
            request_id.to_string(),
            JournalEntry {
                reply: Some(reply.clone()),
            },
        );
        if let Err(e) = j.save() {
            eprintln!("spoke: could not journal the outcome of {request_id}: {e:#}");
        }
        reply
    }

    pub async fn handle(&self, req: SpokeRequest) -> SpokeReply {
        match req {
            SpokeRequest::Authentication { selection, force } => {
                if selection.cli.len() > 20
                    || selection.cwd.len() > crate::MAX_PATH_BYTES
                    || selection.arguments.len() > crate::MAX_ARGUMENTS
                    || selection
                        .arguments
                        .iter()
                        .any(|v| v.len() > crate::MAX_PATH_BYTES)
                    || selection.executable.is_some()
                    || selection.executable_image.is_some()
                    || !Path::new(&selection.cwd).is_absolute()
                {
                    return SpokeReply::err(HerdrError {
                        kind: "bad_request".into(),
                        message: "Invalid remote authentication selection".into(),
                    });
                }
                let value = self
                    .authentication
                    .observe(
                        &selection,
                        "remote",
                        &self.herdr.target(),
                        self.herdr.environment_path(),
                        force,
                    )
                    .await;
                SpokeReply::ok(serde_json::to_value(value).unwrap())
            }
            SpokeRequest::Diagnostics { checkouts } => {
                if checkouts.len() > crate::MAX_CHECKOUTS
                    || checkouts.iter().any(|p| p.len() > crate::MAX_PATH_BYTES)
                {
                    return SpokeReply::err(HerdrError {
                        kind: "bad_request".into(),
                        message: "diagnostic checkout limit exceeded".into(),
                    });
                }
                SpokeReply::ok(
                    serde_json::to_value(
                        crate::doctor::inspect_host(
                            &self.herdr,
                            vec!["claude".into()],
                            checkouts.into_iter().map(PathBuf::from).collect(),
                        )
                        .await,
                    )
                    .unwrap(),
                )
            }
            SpokeRequest::Source { operation } => SpokeReply::from(
                crate::planning::execute(operation)
                    .await
                    .map_err(crate::planning::source_error),
            ),
            SpokeRequest::Agent { .. } => SpokeReply::err(HerdrError {
                kind: "bad_request".into(),
                message: "agent requests require the authenticated agent endpoint".into(),
            }),
            SpokeRequest::PrepareRun { run } => {
                if run.spoke_id.as_deref() != Some(self.spoke_id.as_str())
                    || run.herdr_target.as_ref() != Some(&self.herdr.target())
                {
                    return SpokeReply::err(HerdrError {
                        kind: "identity_mismatch".into(),
                        message: "run belongs to another spoke".into(),
                    });
                }
                SpokeReply::from(self.remote_mcp.prepare(*run).map_err(Into::into))
            }
            SpokeRequest::RetireAgents { run_ids } => {
                SpokeReply::from(self.remote_mcp.retire(&run_ids).await.map_err(Into::into))
            }
            SpokeRequest::SyncAgents {
                acks,
                answers,
                after,
            } => SpokeReply::from(
                self.remote_mcp
                    .sync(&acks, &answers, after)
                    .map_err(Into::into),
            ),
            SpokeRequest::CheckDirectory { path } => SpokeReply::from(
                crate::filesystem_probe(move || {
                    Ok(json!({"exists":Path::new(&path).is_absolute()&&Path::new(&path).is_dir()}))
                })
                .await
                .map_err(Into::into),
            ),
            SpokeRequest::PromptRun {
                request_id,
                run_id,
                pane,
                prompt,
            } => {
                self.once(&request_id, || async {
                    SpokeReply::from(self.remote_mcp.prompt_run(&run_id, &pane, &prompt).await)
                })
                .await
            }
            SpokeRequest::Hello => SpokeReply::ok(json!({
                "spoke_id": self.spoke_id,
                "protocol": PROTOCOL,
                "build": BUILD_LABEL,
                "capabilities": CAPABILITIES,
                "herdr_session": self.herdr.session,
                "herdr_target": self.herdr.target(),
            })),
            SpokeRequest::Panes => SpokeReply::from(self.herdr.panes().await),
            SpokeRequest::CreateTab {
                request_id,
                workspace,
                cwd,
                label,
            } => {
                self.once(&request_id, || async {
                    SpokeReply::from(self.herdr.create_tab(&workspace, &cwd, &label, &[]).await)
                })
                .await
            }
            SpokeRequest::WorkspaceProbe => {
                SpokeReply::from(self.herdr.probe_workspace_support().await)
            }
            SpokeRequest::Workspaces => SpokeReply::from(self.herdr.workspaces().await),
            SpokeRequest::CreateWorkspace {
                request_id,
                cwd,
                label,
            } => {
                if cwd.len() > crate::MAX_PATH_BYTES
                    || !Path::new(&cwd).is_absolute()
                    || label.len() > MAX_WORKSPACE_LABEL
                    || label.is_empty()
                {
                    return SpokeReply::err(HerdrError {
                        kind: "bad_request".into(),
                        message: "workspace create needs an absolute directory and a label of \
                                  at most 512 bytes; nothing was sent to Herdr"
                            .into(),
                    });
                }
                self.once(&request_id, || async {
                    SpokeReply::from(self.herdr.create_workspace(&cwd, &label).await)
                })
                .await
            }
            SpokeRequest::FindTabPane { label } => {
                SpokeReply::from(self.herdr.find_tab_pane(&label).await)
            }
            SpokeRequest::StartAgent {
                request_id,
                name,
                kind,
                pane,
                args,
                ready_timeout_ms,
            } => {
                self.once(&request_id, || async {
                    if let Err(e) = self.remote_mcp.bind_start(&name, &pane).await {
                        return SpokeReply::err(e.into());
                    }
                    let started = self
                        .herdr
                        .start_agent(
                            &name,
                            &kind,
                            &pane,
                            &args,
                            Duration::from_millis(ready_timeout_ms),
                        )
                        .await;
                    match started {
                        Err(e) => SpokeReply::err(e),
                        Ok(()) => {
                            let observed = self.herdr.panes().await.ok().and_then(|panes| {
                                panes.into_iter().find(|p| {
                                    p.pane_id == pane && p.agent.as_deref() == Some(kind.as_str())
                                })
                            });
                            SpokeReply::ok(serde_json::to_value(observed).unwrap_or(Value::Null))
                        }
                    }
                })
                .await
            }
            SpokeRequest::ReadAgent { pane } => {
                SpokeReply::from(self.herdr.read_agent(&pane).await)
            }
            SpokeRequest::FocusPane { pane } => {
                SpokeReply::from(self.herdr.focus_pane(&pane).await)
            }
            SpokeRequest::MarkviewOpen {
                path,
                review,
                port,
                session_id,
                reuse,
            } => {
                if path.len() > crate::MAX_PATH_BYTES {
                    return bad_markview("path is too long");
                }
                let dir = self.state_dir.clone();
                let opened = tokio::task::spawn_blocking(move || {
                    crate::artifacts::spoke_open_markview(
                        &dir,
                        &path,
                        review,
                        port,
                        &session_id,
                        reuse.as_deref(),
                    )
                })
                .await;
                match opened {
                    Ok(Ok(open)) => SpokeReply::ok(serde_json::to_value(open).unwrap()),
                    Ok(Err((kind, message))) => SpokeReply::err(HerdrError {
                        kind: kind.into(),
                        message,
                    }),
                    Err(e) => SpokeReply::err(HerdrError {
                        kind: "markview".into(),
                        message: format!("Markview open failed: {e}"),
                    }),
                }
            }
            SpokeRequest::MarkviewCheck { session } => {
                if !crate::artifacts::spoke_session_sane(&session) {
                    return bad_markview("not a session this spoke could have started");
                }
                let dir = self.state_dir.clone();
                match tokio::task::spawn_blocking(move || {
                    crate::artifacts::spoke_check_markview(&dir, &session)
                })
                .await
                {
                    Ok(check) => SpokeReply::ok(serde_json::to_value(check).unwrap()),
                    Err(e) => SpokeReply::err(HerdrError {
                        kind: "markview".into(),
                        message: format!("Markview check failed: {e}"),
                    }),
                }
            }
            SpokeRequest::MarkviewStop { session } => {
                if !crate::artifacts::spoke_session_sane(&session) {
                    return bad_markview("not a session this spoke could have started");
                }
                let dir = self.state_dir.clone();
                match tokio::task::spawn_blocking(move || {
                    crate::artifacts::spoke_stop_markview(&dir, &session)
                })
                .await
                {
                    Ok(Ok(outcome)) => SpokeReply::ok(json!({ "outcome": outcome })),
                    Ok(Err((kind, message))) => SpokeReply::err(HerdrError {
                        kind: kind.into(),
                        message,
                    }),
                    Err(e) => SpokeReply::err(HerdrError {
                        kind: "markview".into(),
                        message: format!("Markview stop failed: {e}"),
                    }),
                }
            }
            SpokeRequest::Outcome { request_id } => {
                let j = self.journal.lock().unwrap();
                SpokeReply::ok(match j.entries.get(&request_id) {
                    None => json!({"found": false}),
                    Some(e) => json!({"found": true, "reply": e.reply}),
                })
            }
        }
    }
}

fn bad_markview(why: &str) -> SpokeReply {
    SpokeReply::err(HerdrError {
        kind: "bad_request".into(),
        message: format!("Markview request refused: {why}"),
    })
}

/// What the journal says about an operation, as the hub reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The spoke has no record: the operation never started.
    Unrecorded,
    /// Started, with no recorded result.
    Started,
    Done(Result<Value, HerdrError>),
}

pub fn parse_outcome(data: &Value) -> Outcome {
    if data.get("found").and_then(Value::as_bool) != Some(true) {
        return Outcome::Unrecorded;
    }
    match data
        .get("reply")
        .and_then(|r| serde_json::from_value::<SpokeReply>(r.clone()).ok())
    {
        None => Outcome::Started,
        Some(r) if r.ok => Outcome::Done(Ok(r.data)),
        Some(r) => Outcome::Done(Err(r.error.unwrap_or(HerdrError {
            kind: "unavailable".into(),
            message: "the spoke recorded a failure".into(),
        }))),
    }
}

pub fn tab_from(data: &Value) -> Option<NewTab> {
    serde_json::from_value(data.clone()).ok()
}

/// Longest accepted request line, in bytes, including the newline.
const MAX_LINE: u64 = 1 << 20;

async fn serve_conn(spoke: Arc<Spoke>, stream: UnixStream) -> Result<()> {
    let (r, mut w) = stream.into_split();
    let mut r = BufReader::new(r);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = (&mut r)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut buf)
            .await?;
        if n == 0 {
            return Ok(());
        }
        if buf.len() as u64 > MAX_LINE {
            let value = json!({"ok":false,"error":"request line too large"});
            let mut out = serde_json::to_vec(&value)?;
            out.push(b'\n');
            w.write_all(&out).await?;
            return Ok(());
        }
        if let Ok(SpokeRequest::Agent { token, request }) =
            serde_json::from_slice::<SpokeRequest>(&buf)
        {
            let future = async {
                let request = serde_json::from_value(request)?;
                spoke.remote_mcp.agent(&token, request).await
            };
            let result: Result<Value> = tokio::select! {value=future=>value, _=async {loop {match r.fill_buf().await {Ok([])|Err(_)=>break,Ok(_)=>std::future::pending::<()>().await}}}=>return Ok(())};
            let value = match result {
                Ok(v) => v,
                Err(e) => json!({"ok":false,"error":e.to_string()}),
            };
            let mut out = serde_json::to_vec(&value)?;
            out.push(b'\n');
            w.write_all(&out).await?;
            continue;
        }
        let reply = if buf.len() as u64 > MAX_LINE {
            SpokeReply::err(HerdrError {
                kind: "bad_request".into(),
                message: format!("request line exceeds {MAX_LINE} bytes"),
            })
        } else {
            match serde_json::from_slice::<SpokeRequest>(&buf) {
                Ok(req) => spoke.handle(req).await,
                Err(e) => SpokeReply::err(HerdrError {
                    kind: "bad_request".into(),
                    message: format!("bad request: {e}"),
                }),
            }
        };
        let mut out = serde_json::to_vec(&reply)?;
        out.push(b'\n');
        w.write_all(&out).await?;
    }
}

pub async fn serve(listener: crate::daemon::BoundSocket, spoke: Spoke) -> Result<()> {
    let spoke = Arc::new(spoke);
    spoke.remote_mcp.start();
    loop {
        let (stream, _) = crate::accept_unix(&listener).await;
        let spoke = spoke.clone();
        tokio::spawn(async move {
            if let Err(e) = serve_conn(spoke, stream).await {
                eprintln!("spoke connection error: {e:#}");
            }
        });
    }
}

/// Default spoke directory: `$HOME/.drover/spoke`.
pub fn default_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set; pass --state-dir")?;
    Ok(PathBuf::from(home).join(".drover").join("spoke"))
}

/// Copy stdin to the spoke socket and the socket to stdout, so an SSH session
/// becomes a byte pipe to the spoke. Returns when either side closes.
pub async fn relay(socket: &Path) -> Result<()> {
    let stream = UnixStream::connect(socket).await.with_context(|| {
        format!(
            "no spoke is listening on {}: start `drover spoke` on this host",
            socket.display()
        )
    })?;
    let (mut sr, mut sw) = stream.into_split();
    let up = async {
        let mut stdin = tokio::io::stdin();
        tokio::io::copy(&mut stdin, &mut sw).await?;
        sw.shutdown().await
    };
    let down = async {
        let mut stdout = tokio::io::stdout();
        tokio::io::copy(&mut sr, &mut stdout).await?;
        stdout.flush().await
    };
    tokio::select! {
        r = up => r?,
        r = down => r?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reopen a state directory just released. Another test's child can sit
    /// between fork and exec holding a copy of the released flock descriptor
    /// (all of ours are CLOEXEC, so it ends at exec); retry only that
    /// transient refusal, bounded.
    fn reopen(dir: &Path) -> Result<Spoke> {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match Spoke::open(dir, HerdrClient::new("herdr-unused", "none")) {
                Err(error)
                    if error.to_string().contains("already using")
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                result => return result,
            }
        }
    }

    #[tokio::test]
    async fn hello_names_the_build_and_capabilities() {
        let dir = tempfile::tempdir().unwrap();
        let spoke = reopen(dir.path()).unwrap();
        let reply = spoke.handle(SpokeRequest::Hello).await;
        let data = serde_json::to_value(&reply).unwrap();
        assert_eq!(data["data"]["build"], env!("DROVER_BUILD_LABEL"));
        assert_eq!(
            data["data"]["capabilities"],
            serde_json::json!([
                "hello-build",
                "hello-capabilities",
                "markview-sessions",
                "herdr-workspaces"
            ])
        );
        assert_eq!(data["data"]["protocol"], PROTOCOL);
    }

    #[tokio::test]
    async fn an_operation_this_build_cannot_deserialize_gets_a_bad_request_naming_the_variant() {
        // What an older spoke sends for an operation added after it was built:
        // the line fails to deserialize, so the connection stays usable and the
        // reply is a `bad_request` error carrying serde's "unknown variant".
        let dir = tempfile::tempdir().unwrap();
        let spoke = Arc::new(reopen(dir.path()).unwrap());
        let (client, server) = UnixStream::pair().unwrap();
        tokio::spawn(serve_conn(spoke, server));
        let (r, mut w) = client.into_split();
        let mut r = BufReader::new(r);
        w.write_all(b"{\"op\":\"from_a_newer_hub\"}\n{\"op\":\"hello\"}\n")
            .await
            .unwrap();
        let mut first = String::new();
        r.read_line(&mut first).await.unwrap();
        let first: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(first["ok"], false);
        assert_eq!(first["error"]["kind"], "bad_request");
        assert!(
            first["error"]["message"]
                .as_str()
                .unwrap()
                .contains("unknown variant `from_a_newer_hub`"),
            "{first}"
        );
        let mut second = String::new();
        r.read_line(&mut second).await.unwrap();
        let second: Value = serde_json::from_str(&second).unwrap();
        assert_eq!(second["ok"], true, "the connection must stay usable");
    }

    #[test]
    fn the_journal_is_private_even_in_a_directory_left_world_readable() {
        // F2b #11.
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.json");
        let mut journal = Journal::open(path.clone()).unwrap();
        journal
            .entries
            .insert("run:start".into(), JournalEntry { reply: None });
        // A stale, world-readable temp file from an older build must not leak.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, "old").unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
        journal.save().unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
    }

    #[test]
    fn an_unreadable_spoke_identity_is_never_replaced() {
        // F2b #22: a new ID would orphan every run pinned to the old one.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spoke-id");
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(load_or_create_id(dir.path()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), [0xff, 0xfe, 0x00]);
        std::fs::remove_file(&path).unwrap();
        let minted = load_or_create_id(dir.path()).unwrap();
        assert_eq!(load_or_create_id(dir.path()).unwrap(), minted);
        // Permission failures are the same class (root ignores the mode).
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            let result = load_or_create_id(dir.path());
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert!(result.is_err());
            assert_eq!(load_or_create_id(dir.path()).unwrap(), minted);
        }
    }

    #[test]
    fn two_spokes_cannot_share_state_even_with_different_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let herdr = HerdrClient::new("unused", "demo");
        let first =
            Spoke::open_with_socket(dir.path(), herdr.clone(), &dir.path().join("first.sock"))
                .unwrap();
        let before = std::fs::read(dir.path().join("agent-state.json")).unwrap();
        let second =
            Spoke::open_with_socket(dir.path(), herdr.clone(), &dir.path().join("second.sock"));
        assert!(
            second.is_err(),
            "two spokes acquired the same state directory"
        );
        assert!(second.err().unwrap().to_string().contains("already using"));
        assert_eq!(
            std::fs::read(dir.path().join("agent-state.json")).unwrap(),
            before
        );
        drop(first);
        assert!(
            reopen(dir.path()).is_ok(),
            "released state lock remained held"
        );
    }

    #[tokio::test]
    async fn a_request_id_runs_once_and_its_outcome_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let spoke = Spoke::open(dir.path(), HerdrClient::new("herdr-unused", "none")).unwrap();
        let mut runs = 0;
        let first = spoke
            .once("r1", || {
                runs += 1;
                async { SpokeReply::ok(json!({"pane_id": "w1:p9"})) }
            })
            .await;
        assert!(first.ok);
        let again = spoke
            .once("r1", || {
                runs += 1;
                async { SpokeReply::ok(json!({"pane_id": "other"})) }
            })
            .await;
        assert_eq!(runs, 1);
        assert_eq!(again.data["pane_id"], "w1:p9");
        let out = spoke
            .handle(SpokeRequest::Outcome {
                request_id: "r1".into(),
            })
            .await;
        assert!(matches!(parse_outcome(&out.data), Outcome::Done(Ok(_))));
        let none = spoke
            .handle(SpokeRequest::Outcome {
                request_id: "never".into(),
            })
            .await;
        assert_eq!(parse_outcome(&none.data), Outcome::Unrecorded);
    }

    #[tokio::test]
    async fn a_refused_owner_prompt_is_journalled_with_a_kind_proving_nothing_was_typed() {
        let dir = tempfile::tempdir().unwrap();
        let spoke = Spoke::open(dir.path(), HerdrClient::new("herdr-unused", "none")).unwrap();
        let request = || SpokeRequest::PromptRun {
            request_id: "owner-prompt:req-1".into(),
            run_id: "run_missing".into(),
            pane: "w1:p9".into(),
            prompt: "hello".into(),
        };
        let first = spoke.handle(request()).await;
        assert_eq!(first.error.as_ref().unwrap().kind, "unknown_run");
        // The same key returns the journalled reply and never runs again.
        let again = spoke.handle(request()).await;
        assert_eq!(again.error, first.error);
        let out = spoke
            .handle(SpokeRequest::Outcome {
                request_id: "owner-prompt:req-1".into(),
            })
            .await;
        match parse_outcome(&out.data) {
            Outcome::Done(Err(e)) => assert_eq!(e.kind, "unknown_run"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_failed_prompt_never_journals_or_returns_text_that_echoes_the_body() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("herdr");
        let snapshot = r#"{"panes":[{"pane_id":"pane","terminal_id":"terminal","agent_status":"idle"}],"agents":[{"pane_id":"pane","agent":"claude","name":"run_fixture","agent_session":{"kind":"id","value":"conversation"}}]}"#;
        // Like a Herdr that echoes its argv, prompt included, when it fails.
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ncase \"$3 $4\" in\n'api snapshot') printf '%s\\n' '{snapshot}' ;;\n*) echo \"bad argv: $*\" >&2; exit 1 ;;\nesac\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let herdr = HerdrClient::fixture_script(&script, "demo");
        let spoke = Spoke::open(dir.path(), herdr).unwrap();
        let mut run = {
            let mut s = crate::state::Store::open(dir.path().join("hub.json")).unwrap();
            let p = s.create_project("P").unwrap();
            let w = s.create_workstream(&p.id, "W").unwrap();
            s.create_run(&w.id, "claude", "/tmp", "demo").unwrap()
        };
        run.pane_id = Some("pane".into());
        run.terminal_id = Some("terminal".into());
        run.agent_session = Some("conversation".into());
        run.status = crate::state::RunStatus::Running;
        spoke.remote_mcp.prepare(run.clone()).unwrap();
        let marker = "SECRET-MARKER-7f3a";
        let reply = spoke
            .handle(SpokeRequest::PromptRun {
                request_id: "owner-prompt:req-1".into(),
                run_id: run.id.clone(),
                pane: "pane".into(),
                prompt: marker.into(),
            })
            .await;
        let error = reply.error.expect("the prompt failed");
        assert!(!error.message.contains(marker), "{}", error.message);
        let outcome = spoke
            .handle(SpokeRequest::Outcome {
                request_id: "owner-prompt:req-1".into(),
            })
            .await;
        assert!(!outcome.data.to_string().contains(marker));
        let journal = std::fs::read_to_string(dir.path().join("journal.json")).unwrap();
        assert!(journal.contains("owner-prompt:req-1"), "{journal}");
        assert!(!journal.contains(marker), "{journal}");
    }

    #[tokio::test]
    async fn an_operation_started_but_never_finished_is_ambiguous_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        {
            let spoke = Spoke::open(dir.path(), HerdrClient::new("herdr-unused", "none")).unwrap();
            // Simulate a crash between the start record and the outcome.
            let mut j = spoke.journal.lock().unwrap();
            j.entries.insert("r2".into(), JournalEntry { reply: None });
            j.save().unwrap();
        }
        let spoke = reopen(dir.path()).unwrap();
        let out = spoke
            .handle(SpokeRequest::Outcome {
                request_id: "r2".into(),
            })
            .await;
        assert_eq!(parse_outcome(&out.data), Outcome::Started);
        // And a repeat is refused rather than run a second time.
        let r = spoke
            .once("r2", || async { SpokeReply::ok(Value::Null) })
            .await;
        assert_eq!(r.error.unwrap().kind, "ambiguous");
    }

    #[test]
    fn the_spoke_id_is_stable_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let a = load_or_create_id(dir.path()).unwrap();
        assert!(a.starts_with("spoke_"));
        assert_eq!(load_or_create_id(dir.path()).unwrap(), a);
    }

    #[test]
    fn a_failed_directory_sync_reports_an_error_with_the_new_journal_on_disk() {
        // Pinned as it is today: Err is returned although the rename landed.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.json");
        let mut journal = Journal::open(path.clone()).unwrap();
        journal
            .entries
            .insert("run:start".into(), JournalEntry { reply: None });
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            assert!(journal.save().is_err());
        }
        assert!(Journal::open(path.clone())
            .unwrap()
            .entries
            .contains_key("run:start"));
        let _fault = crate::DirectorySyncFault::inject(libc::EOPNOTSUPP);
        journal.save().unwrap();
    }

    #[test]
    fn a_failed_journal_rename_leaves_the_fixed_temp_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.json");
        let journal = Journal::open(path.clone()).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(journal.save().is_err());
        assert!(path.with_extension("json.tmp").is_file());
    }
}
