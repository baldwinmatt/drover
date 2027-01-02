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
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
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
pub(crate) const MANAGED_MULTI_CLI: &str = "managed-codex-opencode";
/// A spoke without it drops, but still receipts, an answer outside the
/// offered choices, so the hub holds such answers back from it.
pub(crate) const OWN_WORDS_ANSWERS: &str = "own-words-answers";
/// Additive features this spoke offers. Peers ignore names they do not know.
pub const CAPABILITIES: &[&str] = &[
    "hello-build",
    "hello-capabilities",
    "markview-sessions",
    "herdr-workspaces",
    "herdr-tab-rename",
    "create-directory",
    "pane-view",
    MANAGED_MULTI_CLI,
    OWN_WORDS_ANSWERS,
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
        #[serde(flatten)]
        relays: crate::remote_mcp::HubRelays,
        /// Answers to relayed calls of any kind.
        #[serde(default, rename = "work_replies")]
        relay_replies: Vec<crate::remote_mcp::RelayReply>,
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
    /// Create a checkout directory, optionally with `git init` (capability
    /// `create-directory`; additive, ADR 0002).
    CreateDirectory {
        path: String,
        #[serde(default)]
        git_init: bool,
    },
    /// Identify this spoke.
    Hello,
    Panes,
    CreateTab {
        request_id: String,
        workspace: String,
        cwd: String,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cli: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        opencode_config: Option<crate::mcp::OpenCodeConfig>,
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
    /// What a pane shows, with its colours (capability `pane-view`; additive,
    /// ADR 0002). Neither the screen nor [`Self::PaneInput`] is journaled.
    ReadScreen {
        pane: String,
    },
    /// Type into a pane that still matches what the owner saw.
    PaneInput {
        pane: String,
        cli: String,
        identity: String,
        text: String,
        keys: Vec<String>,
    },
    FocusPane {
        pane: String,
    },
    /// Rename one Herdr tab by its id (capability `herdr-tab-rename`; additive,
    /// ADR 0002). Cosmetic and idempotent.
    RenameTab {
        tab: String,
        label: String,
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
///
/// `settled_ms` is when the reply was recorded, and what retention counts
/// from. It is additive: an older journal without it still loads (the spoke
/// stamps its settled entries when it opens the file), and an older spoke
/// reading a newer journal ignores it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEntry {
    pub reply: Option<SpokeReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_ms: Option<u64>,
}

impl JournalEntry {
    fn in_flight() -> Self {
        Self {
            reply: None,
            settled_ms: None,
        }
    }
    fn settled(reply: SpokeReply, now: u64) -> Self {
        Self {
            reply: Some(reply),
            settled_ms: Some(now),
        }
    }
}

/// A settled entry is kept at least this long; one that is older and also
/// beyond the newest `JOURNAL_KEEP_SETTLED` settled entries is pruned. A
/// request id pruned this way and replayed re-executes.
const JOURNAL_RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const JOURNAL_KEEP_SETTLED: usize = 1000;

struct Journal {
    path: PathBuf,
    entries: BTreeMap<String, JournalEntry>,
}

impl Journal {
    fn open(path: PathBuf) -> Result<Self> {
        let mut entries: BTreeMap<String, JournalEntry> = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)
                .with_context(|| format!("{} is not a valid journal", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        // An entry settled before this field existed has no time: it starts
        // aging now, so a first open never prunes history it cannot date. The
        // stamps differ (`now - n` for the n-th entry in id order, the only
        // order the file has) so the order is stable and does not depend on
        // tie-breaking at prune time. The stamps are saved once, so the age
        // survives a restart.
        let now = crate::state::now_ms();
        let mut stamped = 0u64;
        for entry in entries.values_mut() {
            if entry.reply.is_some() && entry.settled_ms.is_none() {
                entry.settled_ms = Some(now.saturating_sub(stamped));
                stamped += 1;
            }
        }
        let mut journal = Self { path, entries };
        journal.prune(now);
        if stamped > 0 {
            if let Err(e) = journal.save() {
                eprintln!("spoke: could not save the journal after dating older entries: {e:#}");
            }
        }
        Ok(journal)
    }

    /// Drop settled entries older than the retention window that are also
    /// beyond the newest `JOURNAL_KEEP_SETTLED` settled ones. An in-flight
    /// entry is never dropped. Newest is by `settled_ms`, ties by request id.
    fn prune(&mut self, now: u64) {
        if !self.prunable(now) {
            return;
        }
        let mut settled: Vec<(u64, &String)> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.reply.is_some())
            .map(|(id, entry)| (entry.settled_ms.unwrap_or(now), id))
            .collect();
        settled.sort_by(|a, b| b.cmp(a));
        let drop: Vec<String> = settled[JOURNAL_KEEP_SETTLED..]
            .iter()
            .filter(|(at, _)| now.saturating_sub(*at) > JOURNAL_RETENTION_MS)
            .map(|(_, id)| (*id).clone())
            .collect();
        for id in drop {
            self.entries.remove(&id);
        }
    }

    /// Whether `prune` can drop anything: more than `JOURNAL_KEEP_SETTLED`
    /// settled entries and the oldest of them beyond the window. One pass, no
    /// sort, so the common case is cheap.
    fn prunable(&self, now: u64) -> bool {
        let mut count = 0usize;
        let mut oldest = u64::MAX;
        for entry in self.entries.values().filter(|e| e.reply.is_some()) {
            count += 1;
            oldest = oldest.min(entry.settled_ms.unwrap_or(now));
        }
        count > JOURNAL_KEEP_SETTLED && now.saturating_sub(oldest) > JOURNAL_RETENTION_MS
    }

    fn save(&self) -> Result<()> {
        match self.try_save()? {
            None => Ok(()),
            Some(error) => Err(error),
        }
    }

    /// `Err`: the rename did not happen and the old file is intact. `Ok(Some)`:
    /// the new journal is on disk but its directory sync failed.
    fn try_save(&self) -> Result<Option<anyhow::Error>> {
        // The journal names working directories, panes and agent sessions;
        // like every other spoke state file it is private to the owner.
        Ok(crate::durable::replace(
            &self.path,
            &serde_json::to_vec_pretty(&self.entries)?,
            crate::durable::Temp::Fixed("json.tmp"),
        )?
        .sync_error())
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
                .insert(request_id.to_string(), JournalEntry::in_flight());
            match j.try_save() {
                Ok(None) => {}
                Err(e) => {
                    // Nothing reached disk: the request was never recorded.
                    j.entries.remove(request_id);
                    return SpokeReply::err(HerdrError {
                        kind: "unavailable".into(),
                        message: format!("could not journal the request, so it was not run: {e:#}"),
                    });
                }
                Ok(Some(e)) => {
                    // The in-flight entry landed on disk and only its
                    // directory sync failed. The operation does not run behind
                    // a record the spoke cannot account for, and it did not
                    // run, so the entry is settled in memory as the reply
                    // returned here: a retry gets the same answer until the
                    // spoke restarts, the launch tab reconcile reads a definite
                    // failure rather than Started, and the entry can be pruned. Disk may still hold the in-flight
                    // entry until the next save; a restart before then
                    // answers `ambiguous`, the safe direction.
                    let reply = SpokeReply::err(HerdrError {
                        kind: "unavailable".into(),
                        message: format!(
                            "could not confirm the journal entry reached disk, so the request was not run; a retry gets this same answer until the spoke restarts: {e:#}"
                        ),
                    });
                    j.entries.insert(
                        request_id.to_string(),
                        JournalEntry::settled(reply.clone(), crate::state::now_ms()),
                    );
                    return reply;
                }
            }
        }
        let reply = f().await;
        let mut j = self.journal.lock().unwrap();
        let now = crate::state::now_ms();
        j.entries.insert(
            request_id.to_string(),
            JournalEntry::settled(reply.clone(), now),
        );
        j.prune(now);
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
                            crate::workflow::SUPPORTED_CLIS.map(str::to_owned).to_vec(),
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
                let legacy_reply = run.cli == "claude";
                SpokeReply::from(
                    self.remote_mcp
                        .prepare(*run)
                        .map(|setup| {
                            if legacy_reply {
                                serde_json::json!(setup.args)
                            } else {
                                serde_json::json!(setup)
                            }
                        })
                        .map_err(Into::into),
                )
            }
            SpokeRequest::RetireAgents { run_ids } => {
                SpokeReply::from(self.remote_mcp.retire(&run_ids).await.map_err(Into::into))
            }
            SpokeRequest::SyncAgents {
                acks,
                answers,
                after,
                relays,
                relay_replies,
            } => SpokeReply::from(
                self.remote_mcp
                    .hub_relay(relays, relay_replies)
                    .and_then(|()| self.remote_mcp.sync(&acks, &answers, after))
                    .map_err(Into::into),
            ),
            SpokeRequest::CheckDirectory { path } => SpokeReply::from(
                crate::filesystem_probe(move || {
                    Ok(json!({"exists":Path::new(&path).is_absolute()&&Path::new(&path).is_dir()}))
                })
                .await
                .map_err(Into::into),
            ),
            SpokeRequest::CreateDirectory { path, git_init } => SpokeReply::from(
                crate::checkout_dir::create(&path, git_init)
                    .await
                    .map(|()| json!({})),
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
                cli,
                opencode_config,
            } => {
                if (cli.as_deref() == Some("opencode")) != opencode_config.is_some() {
                    return SpokeReply::err(HerdrError::new(
                        "bad_request",
                        "OpenCode tab configuration does not match the CLI; nothing was sent to Herdr",
                    ));
                }
                let env = crate::mcp::opencode_env(opencode_config.as_ref());
                self.once(&request_id, || async {
                    SpokeReply::from(self.herdr.create_tab(&workspace, &cwd, &label, &env).await)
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
                // This `bad_request` must stay before the journal and before
                // Herdr: the hub reads it as proof that nothing was created and
                // clears its create intent (see the `bad_request` case in
                // daemon/launch.rs). Any later failure needs another error kind.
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
            SpokeRequest::ReadScreen { pane } => {
                SpokeReply::from(self.herdr.read_screen(&pane).await)
            }
            SpokeRequest::PaneInput {
                pane,
                cli,
                identity,
                text,
                keys,
            } => SpokeReply::from(
                self.remote_mcp
                    .pane_input(&pane, &cli, &identity, &text, &keys)
                    .await,
            ),
            SpokeRequest::FocusPane { pane } => {
                SpokeReply::from(self.herdr.focus_pane(&pane).await)
            }
            SpokeRequest::RenameTab { tab, label } => {
                if tab.is_empty()
                    || tab.starts_with('-')
                    || tab.chars().any(char::is_control)
                    || label.is_empty()
                    || label.len() > MAX_WORKSPACE_LABEL
                    || label.chars().any(char::is_control)
                {
                    return SpokeReply::err(HerdrError {
                        kind: "bad_request".into(),
                        message:
                            "tab rename needs a tab id not starting with `-` and a label of 1 to \
                                  512 bytes without control characters; nothing was sent to Herdr"
                                .into(),
                    });
                }
                SpokeReply::from(self.herdr.rename_tab(&tab, &label).await)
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

/// The reply as one line. The hub drops the link on a line over its frame
/// limit, so a longer reply becomes an error instead.
fn reply_line(reply: &SpokeReply) -> serde_json::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(reply)?;
    if line.len() as u64 >= crate::host::MAX_FRAME {
        line = serde_json::to_vec(&SpokeReply::err(HerdrError {
            kind: "reply_too_large".into(),
            message: "the reply is too large to send from the remote host".into(),
        }))?;
    }
    line.push(b'\n');
    Ok(line)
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

impl SpokeRequest {
    /// The wire name of the operation.
    pub(crate) fn op(&self) -> &'static str {
        match self {
            Self::Authentication { .. } => "authentication",
            Self::Diagnostics { .. } => "diagnostics",
            Self::Source { .. } => "source",
            Self::Agent { .. } => "agent",
            Self::PrepareRun { .. } => "prepare_run",
            Self::RetireAgents { .. } => "retire_agents",
            Self::SyncAgents { .. } => "sync_agents",
            Self::PromptRun { .. } => "prompt_run",
            Self::CheckDirectory { .. } => "check_directory",
            Self::CreateDirectory { .. } => "create_directory",
            Self::Hello { .. } => "hello",
            Self::Panes { .. } => "panes",
            Self::CreateTab { .. } => "create_tab",
            Self::FindTabPane { .. } => "find_tab_pane",
            Self::WorkspaceProbe { .. } => "workspace_probe",
            Self::Workspaces { .. } => "workspaces",
            Self::CreateWorkspace { .. } => "create_workspace",
            Self::StartAgent { .. } => "start_agent",
            Self::ReadAgent { .. } => "read_agent",
            Self::ReadScreen { .. } => "read_screen",
            Self::PaneInput { .. } => "pane_input",
            Self::FocusPane { .. } => "focus_pane",
            Self::RenameTab { .. } => "rename_tab",
            Self::Outcome { .. } => "outcome",
            Self::MarkviewOpen { .. } => "markview_open",
            Self::MarkviewCheck { .. } => "markview_check",
            Self::MarkviewStop { .. } => "markview_stop",
        }
    }

    /// Whether the operation is a step on one run, so that both logs record it.
    /// Reads and periodic syncs are not: they would fill the logs.
    pub(crate) fn is_run_step(&self) -> bool {
        matches!(
            self,
            Self::PrepareRun { .. }
                | Self::CreateWorkspace { .. }
                | Self::CreateTab { .. }
                | Self::StartAgent { .. }
                | Self::PromptRun { .. }
                | Self::FocusPane { .. }
                | Self::RenameTab { .. }
        )
    }

    /// The run the operation acts on: named by the request, or else the prefix
    /// of its action ID (`run_…:start`).
    pub(crate) fn run_id<'a>(&'a self, action_id: &'a str) -> Option<&'a str> {
        match self {
            Self::PromptRun { run_id, .. } => Some(run_id),
            Self::PrepareRun { run } => Some(&run.id),
            _ => action_id
                .split(':')
                .next()
                .filter(|id| id.starts_with("run_")),
        }
    }
}

/// What a hub sends beside an operation so both logs name it the same way. Additive
/// (ADR 0002): an older spoke ignores it.
#[derive(Deserialize)]
struct Correlation {
    action_id: Option<String>,
}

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
                Ok(req) => {
                    let action = serde_json::from_slice::<Correlation>(&buf)
                        .ok()
                        .and_then(|sent| sent.action_id);
                    let logged = action
                        .as_deref()
                        .map(|action| (req.op(), action, req.run_id(action).map(String::from)));
                    let reply = spoke.handle(req).await;
                    if let Some((op, action, run)) = logged {
                        crate::log::Event::request(
                            "spoke_request",
                            reply.ok,
                            op,
                            action,
                            run.as_deref(),
                        )
                        .emit();
                    }
                    reply
                }
                Err(e) => SpokeReply::err(HerdrError {
                    kind: "bad_request".into(),
                    message: format!("bad request: {e}"),
                }),
            }
        };
        w.write_all(&reply_line(&reply)?).await?;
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
/// becomes a byte pipe to the spoke. Returns when either side closes; a panic
/// exits the process with status 101.
pub async fn relay(socket: &Path) -> Result<()> {
    relay_to(socket, tokio::io::stdout()).await
}

async fn relay_to(
    socket: &Path,
    mut stdout: impl AsyncWrite + Send + Unpin + 'static,
) -> Result<()> {
    let stream = UnixStream::connect(socket).await.with_context(|| {
        format!(
            "no spoke is listening on {}: start `drover spoke` on this host",
            socket.display()
        )
    })?;
    let (mut sr, mut sw) = stream.into_split();
    // A task, so that a panic returns here instead of unwinding out of
    // `block_on`: that drops the runtime, which waits for tokio's blocking stdin
    // read and stdout write, and neither can be cancelled.
    let pipe = tokio::spawn(async move {
        let up = async {
            let mut stdin = tokio::io::stdin();
            tokio::io::copy(&mut stdin, &mut sw).await?;
            sw.shutdown().await
        };
        let down = async {
            tokio::io::copy(&mut sr, &mut stdout).await?;
            stdout.flush().await
        };
        tokio::select! {
            r = up => r,
            r = down => r,
        }
    });
    match pipe.await {
        Ok(copied) => Ok(copied?),
        Err(_) => std::process::exit(101),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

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

    const PANICKING_RELAY_SOCKET: &str = "DROVER_TEST_PANICKING_RELAY_SOCKET";

    struct PanicOnWrite;

    impl AsyncWrite for PanicOnWrite {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            _: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            panic!("forced relay panic")
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// Runs itself in a child process, whose exit is what is under test.
    #[test]
    fn a_relay_panic_exits_while_stdin_is_being_read() {
        if let Some(socket) = std::env::var_os(PANICKING_RELAY_SOCKET) {
            // As in `main`: the runtime is dropped while a panic unwinds.
            let _ = tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(relay_to(Path::new(&socket), PanicOnWrite));
            unreachable!("the relay outlived its panic");
        }
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("spoke.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("spoke::tests::a_relay_panic_exits_while_stdin_is_being_read")
            .env(PANICKING_RELAY_SOCKET, &socket)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // The panic report must not matter: #106's stderr had no reader.
        drop(child.stderr.take());
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut peer = loop {
            if let Ok((peer, _)) = listener.accept() {
                break peer;
            }
            assert!(
                child.try_wait().unwrap().is_none() && std::time::Instant::now() < deadline,
                "the relay never connected"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        // macOS hands the listener's non-blocking mode to the accepted socket.
        peer.set_nonblocking(false).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        // A forwarded line shows that the relay is reading stdin.
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"up\n").unwrap();
        let mut forwarded = [0; 3];
        peer.read_exact(&mut forwarded).unwrap();
        peer.write_all(b"down\n").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("timed out waiting for the relay to exit");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(status.code(), Some(101));
    }

    #[tokio::test]
    async fn a_tab_rename_outside_the_bounds_is_refused_before_herdr() {
        let dir = tempfile::tempdir().unwrap();
        let spoke = reopen(dir.path()).unwrap();
        let long = "x".repeat(MAX_WORKSPACE_LABEL + 1);
        for (tab, label) in [
            ("", "ok"),
            ("-t", "ok"),
            ("w1:t\u{7}1", "ok"),
            ("w1:t1", ""),
            ("w1:t1", long.as_str()),
            ("w1:t1", "a\0b"),
            ("w1:t1", "a\u{1b}[31mb"),
            ("w1:t1", "a\nb"),
        ] {
            let reply = spoke
                .handle(SpokeRequest::RenameTab {
                    tab: tab.into(),
                    label: label.into(),
                })
                .await;
            let error = reply
                .error
                .unwrap_or_else(|| panic!("{tab:?} {label:?} was accepted"));
            assert_eq!(error.kind, "bad_request", "{tab:?} {label:?}");
            assert!(error.message.contains("nothing was sent to Herdr"));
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
                "herdr-workspaces",
                "herdr-tab-rename",
                "create-directory",
                "pane-view",
                "managed-codex-opencode",
                "own-words-answers"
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
            .insert("run:start".into(), JournalEntry::in_flight());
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

    #[test]
    fn a_reply_over_the_frame_limit_is_refused_instead_of_dropping_the_link() {
        let short = reply_line(&SpokeReply::ok(json!("ok"))).unwrap();
        assert!(short.starts_with(br#"{"ok":true"#));
        // Under the limit as a screen, over it once each escape is written as JSON.
        let colored = "\x1b".repeat(crate::host::MAX_FRAME as usize / 4);
        let line = reply_line(&SpokeReply::ok(json!(colored))).unwrap();
        let reply: SpokeReply = serde_json::from_slice(&line).unwrap();
        assert_eq!(reply.error.unwrap().kind, "reply_too_large");
    }

    #[tokio::test]
    async fn typed_text_is_never_journaled_or_echoed_by_a_failed_send() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        crate::write_script(
            &bin,
            r#"#!/bin/sh
case "$3 $4" in
  "api snapshot") echo '{"result":{"panes":[{"pane_id":"w1:p1","terminal_id":"term_a","agent":"claude"}]}}' ;;
  "pane process-info") echo '{"result":{"process_info":{"foreground_processes":[{"name":"claude"}]}}}' ;;
  *) echo "failed: $*" >&2; exit 1 ;;
esac
"#,
        );
        let spoke =
            Spoke::open(dir.path(), HerdrClient::new(bin.to_str().unwrap(), "demo")).unwrap();
        let marker = "typed-secret";
        let reply = spoke
            .handle(SpokeRequest::PaneInput {
                pane: "w1:p1".into(),
                cli: "claude".into(),
                identity: r#"["w1:p1","term_a",null]"#.into(),
                text: marker.into(),
                keys: vec![],
            })
            .await;
        let error = reply.error.unwrap();
        assert!(error.message.contains("may have been typed"), "{error:?}");
        assert!(!error.message.contains(marker), "{error:?}");
        assert!(!dir.path().join("journal.json").exists());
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
            j.entries.insert("r2".into(), JournalEntry::in_flight());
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
            .insert("run:start".into(), JournalEntry::in_flight());
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            let error = journal.save().unwrap_err();
            assert!(
                format!("{error:#}").contains("Input/output error"),
                "{error:#}"
            );
        }
        assert!(Journal::open(path.clone())
            .unwrap()
            .entries
            .contains_key("run:start"));
        let _fault = crate::DirectorySyncFault::inject(libc::EOPNOTSUPP);
        journal.save().unwrap();
    }

    fn settled_ok() -> SpokeReply {
        SpokeReply::ok(Value::Null)
    }

    fn journal_with(
        dir: &Path,
        settled: impl IntoIterator<Item = (String, u64)>,
        in_flight: impl IntoIterator<Item = &'static str>,
    ) -> Journal {
        let mut journal = Journal::open(dir.join("journal.json")).unwrap();
        for (id, at) in settled {
            journal
                .entries
                .insert(id, JournalEntry::settled(settled_ok(), at));
        }
        for id in in_flight {
            journal.entries.insert(id.into(), JournalEntry::in_flight());
        }
        journal
    }

    #[tokio::test]
    async fn a_save_that_landed_but_failed_to_sync_settles_the_entry_as_the_unavailable_reply() {
        let dir = tempfile::tempdir().unwrap();
        let ran = std::sync::atomic::AtomicUsize::new(0);
        let run = || async {
            ran.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            settled_ok()
        };
        let first;
        {
            let spoke = Spoke::open(dir.path(), HerdrClient::new("herdr-unused", "none")).unwrap();
            first = {
                let _fault = crate::DirectorySyncFault::inject(libc::EIO);
                spoke.once("r1", run).await
            };
            assert_eq!(first.error.as_ref().unwrap().kind, "unavailable");
            assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 0, "not run");
            // The entry is settled in memory as that reply, with a time.
            {
                let j = spoke.journal.lock().unwrap();
                let entry = &j.entries["r1"];
                assert_eq!(entry.reply.as_ref().unwrap().error, first.error);
                assert!(entry.settled_ms.is_some());
            }
            // Retries get the same answer and never run.
            for _ in 0..2 {
                let retry = spoke.once("r1", run).await;
                assert_eq!(retry.error, first.error);
            }
            assert_eq!(
                ran.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "never run"
            );
            // The Outcome read is a recorded failure, not Started. Only the
            // launch tab reconcile treats `unavailable` as a definite failure;
            // the owner-prompt reconcile and the launch start reconcile settle
            // it as Unknown.
            let out = spoke
                .handle(SpokeRequest::Outcome {
                    request_id: "r1".into(),
                })
                .await;
            assert_eq!(
                parse_outcome(&out.data),
                Outcome::Done(Err(first.error.clone().unwrap()))
            );
        }
        // Disk still holds the in-flight entry (no save since): a restart
        // answers `ambiguous`, the safe direction, and still never runs it.
        let spoke = reopen(dir.path()).unwrap();
        let replay = spoke.once("r1", run).await;
        assert_eq!(replay.error.unwrap().kind, "ambiguous");
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_settled_unavailable_entry_from_a_unsynced_save_is_prunable() {
        let dir = tempfile::tempdir().unwrap();
        let spoke = Spoke::open(dir.path(), HerdrClient::new("herdr-unused", "none")).unwrap();
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            spoke.once("r1", || async { settled_ok() }).await;
        }
        let mut j = spoke.journal.lock().unwrap();
        let at = j.entries["r1"].settled_ms.unwrap();
        // Make it the oldest of more than 1000 settled entries, past the window.
        for n in 0..JOURNAL_KEEP_SETTLED {
            j.entries.insert(
                format!("newer-{n:04}"),
                JournalEntry::settled(settled_ok(), at + 1 + n as u64),
            );
        }
        j.prune(at + JOURNAL_RETENTION_MS + 1);
        assert!(
            !j.entries.contains_key("r1"),
            "pruned like any settled entry"
        );
        assert_eq!(j.entries.len(), JOURNAL_KEEP_SETTLED);
    }

    #[tokio::test]
    async fn a_save_that_fails_before_the_rename_forgets_the_entry_and_a_retry_runs() {
        let dir = tempfile::tempdir().unwrap();
        let spoke = Spoke::open(dir.path(), HerdrClient::new("herdr-unused", "none")).unwrap();
        let path = dir.path().join("journal.json");
        // A directory where the journal belongs: the rename cannot land.
        std::fs::create_dir(&path).unwrap();
        let ran = std::sync::atomic::AtomicUsize::new(0);
        let run = || async {
            ran.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            settled_ok()
        };
        let first = spoke.once("r1", run).await;
        let error = first.error.unwrap();
        assert_eq!(error.kind, "unavailable");
        assert!(
            error.message.contains("so it was not run"),
            "{}",
            error.message
        );
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(!spoke.journal.lock().unwrap().entries.contains_key("r1"));
        std::fs::remove_dir(&path).unwrap();
        let retry = spoke.once("r1", run).await;
        assert!(retry.ok, "{retry:?}");
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn pruning_drops_only_old_settled_entries_beyond_the_newest_thousand() {
        let dir = tempfile::tempdir().unwrap();
        let now = 10 * JOURNAL_RETENTION_MS;
        let old = now - JOURNAL_RETENTION_MS - 1;
        let recent = now - JOURNAL_RETENTION_MS + 1;
        // 1200 settled entries, all older than the window; ids sort by age.
        let mut settled: Vec<(String, u64)> = (0..1200)
            .map(|n| (format!("old-{n:04}"), old - (1199 - n)))
            .collect();
        // Two recent entries that rank below the newest 1000 once the old
        // ones are counted by time, but are inside the window.
        settled.push(("recent-a".into(), recent));
        settled.push(("recent-b".into(), recent));
        let mut journal = journal_with(dir.path(), settled, ["in-flight-ancient"]);
        journal.prune(now);
        // The newest 1000 settled are kept: the two recent plus the newest 998 old.
        assert!(journal.entries.contains_key("recent-a"));
        assert!(journal.entries.contains_key("recent-b"));
        assert!(journal.entries.contains_key("in-flight-ancient"));
        let kept_old = journal
            .entries
            .keys()
            .filter(|id| id.starts_with("old-"))
            .count();
        assert_eq!(kept_old, 998);
        assert!(journal.entries.contains_key("old-1199"), "newest old kept");
        assert!(!journal.entries.contains_key("old-0000"), "oldest dropped");
        assert_eq!(journal.entries.len(), 998 + 2 + 1);
    }

    #[test]
    fn pruning_keeps_entries_inside_the_window_even_beyond_the_newest_thousand() {
        let dir = tempfile::tempdir().unwrap();
        let now = 10 * JOURNAL_RETENTION_MS;
        let inside = now - JOURNAL_RETENTION_MS + 1;
        let settled: Vec<_> = (0..1100)
            .map(|n| (format!("fresh-{n:04}"), inside + n))
            .collect();
        let mut journal = journal_with(dir.path(), settled, []);
        journal.prune(now);
        assert_eq!(
            journal.entries.len(),
            1100,
            "nothing inside the window goes"
        );
        // Exactly at the window edge is still kept; one millisecond past goes.
        let mut journal = journal_with(
            dir.path(),
            (0..1001).map(|n| {
                (
                    format!("edge-{n:04}"),
                    now - JOURNAL_RETENTION_MS + 1000 + n,
                )
            }),
            [],
        );
        journal.entries.insert(
            "at-edge".into(),
            JournalEntry::settled(settled_ok(), now - JOURNAL_RETENTION_MS),
        );
        journal.entries.insert(
            "past-edge".into(),
            JournalEntry::settled(settled_ok(), now - JOURNAL_RETENTION_MS - 1),
        );
        journal.prune(now);
        assert!(journal.entries.contains_key("at-edge"));
        assert!(!journal.entries.contains_key("past-edge"));
    }

    #[test]
    fn pruning_never_drops_an_in_flight_entry() {
        let dir = tempfile::tempdir().unwrap();
        let now = 100 * JOURNAL_RETENTION_MS;
        let settled: Vec<_> = (0..1500).map(|n| (format!("s-{n:04}"), 1 + n)).collect();
        let mut journal = journal_with(dir.path(), settled, ["a", "b"]);
        journal.prune(now);
        assert_eq!(journal.entries.len(), 1002);
        assert!(journal.entries["a"].reply.is_none() && journal.entries["b"].reply.is_none());
    }

    fn legacy_journal(path: &Path) {
        // The format before `settled_ms`: reply only, one entry in flight.
        let mut old = serde_json::Map::new();
        for n in 0..1100 {
            old.insert(
                format!("r-{n:04}"),
                json!({"reply": {"ok": true, "error": null, "data": null}}),
            );
        }
        old.insert("started".into(), json!({"reply": null}));
        std::fs::write(path, serde_json::to_vec(&old).unwrap()).unwrap();
    }

    #[test]
    fn an_older_journal_without_settled_times_loads_and_ages_from_the_first_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.json");
        legacy_journal(&path);
        let before = crate::state::now_ms();
        let mut journal = Journal::open(path.clone()).unwrap();
        // Undated history is not pruned by being opened.
        assert_eq!(journal.entries.len(), 1101);
        let newest = journal.entries["r-0000"].settled_ms.expect("stamped");
        assert!(newest >= before);
        assert!(journal.entries["started"].settled_ms.is_none());
        // Stamps are distinct and ordered by id, stable and deterministic.
        assert_eq!(
            journal.entries["r-1099"].settled_ms,
            Some(newest - 1099),
            "the n-th entry is stamped n milliseconds older"
        );
        // It ages from those stamps: just inside the window nothing goes, past
        // it the surplus does (the oldest stamps first), and the in-flight
        // entry stays.
        journal.prune(newest + JOURNAL_RETENTION_MS - 1099);
        assert_eq!(journal.entries.len(), 1101);
        journal.prune(newest + JOURNAL_RETENTION_MS + 1);
        assert_eq!(journal.entries.len(), 1001);
        assert!(journal.entries.contains_key("started"));
        assert!(journal.entries.contains_key("r-0000"));
        assert!(!journal.entries.contains_key("r-1099"));
    }

    #[test]
    fn dating_an_older_journal_is_saved_so_the_age_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.json");
        legacy_journal(&path);
        let first = Journal::open(path.clone()).unwrap();
        let on_disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            on_disk["r-0007"]["settled_ms"],
            json!(first.entries["r-0007"].settled_ms.unwrap())
        );
        assert!(on_disk["started"].get("settled_ms").is_none());
        // A second open keeps the same stamps rather than starting over.
        let second = Journal::open(path.clone()).unwrap();
        for (id, entry) in &first.entries {
            assert_eq!(entry.settled_ms, second.entries[id].settled_ms, "{id}");
        }
        // A known older stamp on disk survives a reopen.
        // One hour before the stamped ones: older than the rest, inside the
        // retention window, so the reopen keeps it.
        let known = first.entries["r-0050"].settled_ms.unwrap() - 3_600_000;
        let mut edited = on_disk;
        edited["r-0050"]["settled_ms"] = json!(known);
        std::fs::write(&path, serde_json::to_vec(&edited).unwrap()).unwrap();
        let third = Journal::open(path).unwrap();
        assert_eq!(third.entries["r-0050"].settled_ms, Some(known));
    }

    #[test]
    fn a_journal_with_no_undated_entries_is_not_rewritten_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.json");
        assert!(!path.exists());
        Journal::open(path.clone()).unwrap();
        assert!(!path.exists(), "nothing to stamp, nothing saved");
    }

    #[test]
    fn prune_has_nothing_to_do_unless_over_the_count_and_past_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let now = 10 * JOURNAL_RETENTION_MS;
        let old = now - JOURNAL_RETENTION_MS - 1;
        let inside = now - JOURNAL_RETENTION_MS;
        let ids = |n: usize, at: u64| -> Vec<(String, u64)> {
            (0..n).map(|i| (format!("s-{i:04}"), at)).collect()
        };
        // At the count: never prunable, however old.
        assert!(!journal_with(dir.path(), ids(1000, old), []).prunable(now));
        // Over the count but the oldest is inside the window.
        assert!(!journal_with(dir.path(), ids(1001, inside), []).prunable(now));
        // Over the count and the oldest is past the window.
        assert!(journal_with(dir.path(), ids(1001, old), []).prunable(now));
        // In-flight entries do not count toward the settled total.
        assert!(!journal_with(dir.path(), ids(1000, old), ["a", "b"]).prunable(now));
    }

    #[test]
    fn the_settled_time_is_additive_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.json");
        let journal = journal_with(dir.path(), [("done".to_string(), 42)], ["open"]);
        journal.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["done"]["settled_ms"], 42);
        assert!(value["open"].get("settled_ms").is_none(), "{text}");
        // What an older spoke reads: the entry with only the fields it knows.
        #[derive(Deserialize)]
        struct Before {
            reply: Option<SpokeReply>,
        }
        let before: BTreeMap<String, Before> = serde_json::from_str(&text).unwrap();
        assert!(before["done"].reply.is_some() && before["open"].reply.is_none());
        // And this spoke reads an entry carrying fields it does not know.
        std::fs::write(
            &path,
            br#"{"x":{"reply":null,"settled_ms":null,"future_field":1}}"#,
        )
        .unwrap();
        assert!(Journal::open(path).unwrap().entries.contains_key("x"));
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
