//! Hosts: where a Herdr session lives. `Local` runs the Herdr CLI directly;
//! `Remote` reaches a spoke over an SSH relay and verifies its identity.
//!
//! A call over the link ends one of three ways, and the difference matters
//! for launches: it was never sent (`host_unreachable`, a confirmed non-launch),
//! its reply was lost after sending (`link_lost`, an unknown outcome), or the
//! spoke answered with a Herdr error.

use crate::herdr::{HerdrClient, HerdrError, HerdrTarget, NewTab, Pane};
use crate::spoke::{parse_outcome, tab_from, Outcome, SpokeReply, SpokeRequest};
use crate::state::TurnMark;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::process::Stdio;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Prefix of the error for a reply that never arrived within its budget.
const NO_REPLY: &str = "no reply within";
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// The spoke's create_tab chains up to three 5 s Herdr steps (tab create, cwd
/// probe, then tab close or terminal backfill), plus transport grace.
const CREATE_TAB_TIMEOUT: Duration = Duration::from_secs(20);
/// Herdr's own 10 s create bound, plus the relay's grace. Middle bound: herdr.rs's
/// 10 s < this 20 s spoke call < the hub's 30 s settle window in daemon/launch.rs. A
/// build-time check in daemon/launch.rs keeps that order.
pub(crate) const WORKSPACE_CREATE_TIMEOUT: Duration = Duration::from_secs(20);
pub(crate) const SOURCE_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest line either end of the link sends.
pub(crate) const MAX_FRAME: u64 = 1 << 20;
/// Covers the spoke's short wait for its own typing, then its checks and sends,
/// each bounded by the Herdr timeout.
const PANE_INPUT_TIMEOUT: Duration = Duration::from_secs(25);
/// Outlasts the spoke's own bounds on mkdir (5 s) and `git init` (10 s).
const CREATE_DIRECTORY_TIMEOUT: Duration = Duration::from_secs(20);
/// Opening a session waits for Markview to answer on the source host.
const MARKVIEW_TIMEOUT: Duration = Duration::from_secs(40);

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The turn mark in a spoke's `prompt_run` reply.
pub fn turn_mark_of(reply: serde_json::Value) -> Option<TurnMark> {
    serde_json::from_value(reply).unwrap_or_default()
}

/// How to reach one remote host.
#[derive(Debug, Clone)]
pub struct RemoteConfig {
    pub id: String,
    pub target: String,
    pub ssh_bin: String,
    /// The `drover` executable on the remote host.
    pub remote_drover: String,
    /// The spoke socket on the remote host; the relay's default when absent.
    pub spoke_socket: Option<String>,
}

/// Characters allowed in values that end up in the remote command line.
pub fn is_shell_safe(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./~-@:=+,".contains(c))
        && !s.starts_with('-')
}

impl RemoteConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.id.is_empty()
            || self.id == crate::state::LOCAL_HOST
            || !self
                .id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        {
            anyhow::bail!(
                "host name '{}' must be lowercase letters, digits, '-' or '_', and not 'local'",
                self.id
            );
        }
        if !is_shell_safe(&self.target) {
            anyhow::bail!("host '{}': unusable SSH target '{}'", self.id, self.target);
        }
        if !is_shell_safe(&self.remote_drover) {
            anyhow::bail!("unusable --remote-drover '{}'", self.remote_drover);
        }
        if let Some(s) = &self.spoke_socket {
            if !is_shell_safe(s) {
                anyhow::bail!("unusable --spoke-socket '{s}'");
            }
        }
        Ok(())
    }

    fn remote_command(&self) -> String {
        match &self.spoke_socket {
            Some(s) => format!("{} relay --socket {}", self.remote_drover, s),
            None => format!("{} relay", self.remote_drover),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostState {
    /// No attempt has finished yet.
    Connecting,
    Connected,
    /// SSH, the relay or the spoke could not be reached.
    Unreachable,
    /// A different spoke answered at the configured target.
    IdentityMismatch,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinkStatus {
    #[serde(default)]
    pub herdr_target: Option<HerdrTarget>,
    pub state: HostState,
    pub detail: String,
    /// The spoke ID last seen.
    pub spoke_id: Option<String>,
    pub herdr_session: Option<String>,
    pub last_seen_ms: Option<u64>,
    pub down_since_ms: Option<u64>,
    /// Counts outages; a reconnect ends the current one.
    pub outage: u64,
    pub dismissed_outage: Option<u64>,
}

#[derive(Clone)]
struct ConnectionIdentity {
    target: Option<HerdrTarget>,
    spoke: String,
    session: String,
    epoch: u64,
    alive: Arc<AtomicBool>,
}

#[derive(Default)]
struct Binding {
    spoke: Option<String>,
    epoch: u64,
}

struct Conn {
    hello: Value,
    identity: Option<ConnectionIdentity>,
    alive: Arc<AtomicBool>,
    _child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    stderr: Arc<Mutex<String>>,
}

impl Conn {
    fn is_live(&mut self) -> bool {
        if !matches!(self._child.try_wait(), Ok(None)) {
            self.alive.store(false, Ordering::SeqCst);
        }
        self.alive.load(Ordering::SeqCst)
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
    }
}

pub type StatusSaver = Box<dyn Fn(&LinkStatus) -> anyhow::Result<()> + Send + Sync>;
pub type PinSaver = Box<dyn Fn(Option<&str>) -> anyhow::Result<()> + Send + Sync>;

/// An SSH relay to one spoke.
pub struct Link {
    pub cfg: RemoteConfig,
    status: Mutex<LinkStatus>,
    pinned: Mutex<Binding>,
    /// Idle connection. A call takes it, so a long launch never queues the
    /// polls behind it: they open another connection.
    idle: Mutex<Option<Conn>>,
    save_pin: PinSaver,
    save_status: StatusSaver,
    controls: tokio::sync::RwLock<()>,
    status_writes: Mutex<()>,
    diagnostic_ssh: bool,
    retired: AtomicBool,
    /// The spoke identity, protocol and Hello sequence number of the last
    /// Hello this hub accepted; cleared when a later Hello is refused, and
    /// read only while that identity is still the pinned one.
    accepted_protocol: Mutex<Option<(String, u64, u64)>>,
    /// Numbers each answered Hello. Connects can overlap on one Link (calls
    /// from several tasks each open their own socket), so a refused handshake
    /// may only forget a record written by an earlier Hello than its own.
    hello_seq: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    checkpoint_reached: Mutex<Option<std::sync::mpsc::Sender<u32>>>,
}

#[derive(Debug)]
enum CallErr {
    NotSent(String),
    Lost(String),
    Remote(HerdrError),
    Obsolete(String),
}

impl CallErr {
    fn into_herdr(self) -> HerdrError {
        match self {
            CallErr::NotSent(m) => HerdrError {
                kind: "host_unreachable".into(),
                message: m,
            },
            CallErr::Lost(m) => HerdrError {
                kind: "link_lost".into(),
                message: m,
            },
            CallErr::Remote(e) => e,
            CallErr::Obsolete(message) => HerdrError {
                kind: "identity_mismatch".into(),
                message,
            },
        }
    }
}

impl Link {
    pub fn new(
        cfg: RemoteConfig,
        pinned: Option<String>,
        saved: Option<LinkStatus>,
        save_pin: PinSaver,
        save_status: StatusSaver,
    ) -> Arc<Self> {
        Arc::new(Self {
            status: Mutex::new(saved.unwrap_or(LinkStatus {
                herdr_target: None,
                state: HostState::Connecting,
                detail: "not connected yet".into(),
                spoke_id: pinned.clone(),
                herdr_session: None,
                last_seen_ms: None,
                down_since_ms: None,
                outage: 0,
                dismissed_outage: None,
            })),
            cfg,
            pinned: Mutex::new(Binding {
                spoke: pinned,
                epoch: 0,
            }),
            idle: Mutex::new(None),
            save_pin,
            save_status,
            controls: tokio::sync::RwLock::new(()),
            status_writes: Mutex::new(()),
            diagnostic_ssh: false,
            retired: AtomicBool::new(false),
            accepted_protocol: Mutex::new(None),
            hello_seq: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            checkpoint_reached: Mutex::new(None),
        })
    }

    /// A read-only setup probe must never enroll/update SSH host keys, even
    /// when the owner's normal SSH configuration permits those mutations.
    pub fn diagnostic(cfg: RemoteConfig) -> Arc<Self> {
        let mut link = Self::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())));
        Arc::get_mut(&mut link).unwrap().diagnostic_ssh = true;
        link
    }

    /// Inspect the exact configured route and current pin without persisting
    /// a binding, outage or SSH trust update as a diagnostic side effect.
    pub(crate) fn diagnostic_copy(&self) -> Arc<Self> {
        let mut copy = Self::new(
            self.cfg.clone(),
            self.pinned(),
            Some(self.status()),
            Box::new(|_| Ok(())),
            Box::new(|_| Ok(())),
        );
        Arc::get_mut(&mut copy).unwrap().diagnostic_ssh = true;
        copy
    }

    /// Invalidate all existing and future connections after an owner config edit.
    pub fn retire(&self) {
        self.retired.store(true, Ordering::SeqCst);
        self.idle.lock().unwrap().take();
    }
    pub fn status(&self) -> LinkStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn is_connected(&self) -> bool {
        !self.retired.load(Ordering::SeqCst)
            && self.status.lock().unwrap().state == HostState::Connected
    }

    pub fn pinned(&self) -> Option<String> {
        self.pinned.lock().unwrap().spoke.clone()
    }

    /// Persist without holding status while calling the Store callback. A
    /// separate writer gate keeps concurrent status checkpoints in order.
    fn update_status(
        &self,
        f: impl FnOnce(&mut LinkStatus) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let _writer = self.status_writes.lock().unwrap();
        self.update_status_serial(f)
    }
    // Caller holds status_writes, but no status/pin lock crosses a callback.
    fn update_status_serial(
        &self,
        f: impl FnOnce(&mut LinkStatus) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let (old, next) = {
            let mut current = self.status.lock().unwrap();
            let old = current.clone();
            if let Err(e) = f(&mut current) {
                *current = old;
                return Err(e);
            }
            (old, current.clone())
        };
        if old == next {
            return Ok(());
        }
        if let Err(e) = (self.save_status)(&next) {
            *self.status.lock().unwrap() = old;
            return Err(e);
        }
        Ok(())
    }
    pub fn dismiss(&self, expected_outage: u64) -> anyhow::Result<()> {
        self.update_status(|s| {
            anyhow::ensure!(
                s.outage == expected_outage && s.down_since_ms.is_some(),
                "the host outage changed; refresh before dismissing"
            );
            s.dismissed_outage = Some(expected_outage);
            Ok(())
        })
    }
    /// Bind only the identity displayed in the owner's action, after checking
    /// a fresh connection. A different next responder is never trusted.
    pub async fn rebind(&self, expected_spoke: &str) -> anyhow::Result<()> {
        let _guard = self.controls.write().await;
        let displayed = self.status();
        anyhow::ensure!(
            displayed.state == HostState::IdentityMismatch
                && displayed.spoke_id.as_deref() == Some(expected_spoke),
            "the displayed spoke changed; refresh before rebinding"
        );
        let mut conn = self.spawn().await.map_err(anyhow::Error::msg)?;
        let hello = Self::roundtrip(&mut conn, &SpokeRequest::Hello, HELLO_TIMEOUT)
            .await
            .map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            hello.ok
                && crate::spoke::accepts_protocol(
                    hello.data.get("protocol").and_then(Value::as_u64)
                )
                && hello.data.get("spoke_id").and_then(Value::as_str) == Some(expected_spoke),
            "a different spoke answered; refresh before rebinding"
        );
        let session = hello
            .data
            .get("herdr_session")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("spoke did not name its execution session"))?;
        let _writer = self.connection_checkpoint(&conn);
        anyhow::ensure!(conn.is_live(), "spoke relay exited during rebind handshake");
        let epoch = self
            .pinned
            .lock()
            .unwrap()
            .epoch
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("binding epoch exhausted"))?;
        (self.save_pin)(Some(expected_spoke))?;
        {
            let mut binding = self.pinned.lock().unwrap();
            binding.epoch = epoch;
            binding.spoke = Some(expected_spoke.into());
        }
        let target = hello_target(&hello.data);
        conn.identity = Some(ConnectionIdentity {
            target: target.clone(),
            spoke: expected_spoke.into(),
            session: session.into(),
            epoch,
            alive: conn.alive.clone(),
        });
        self.mark_ok_serial(expected_spoke, Some(session), target.as_ref());
        *self.idle.lock().unwrap() = Some(conn);
        Ok(())
    }
    #[cfg(test)]
    fn mark_ok(&self, spoke_id: &str, session: Option<&str>) {
        let _writer = self.status_writes.lock().unwrap();
        self.mark_ok_serial(spoke_id, session, None);
    }
    fn mark_ok_serial(&self, spoke_id: &str, session: Option<&str>, target: Option<&HerdrTarget>) {
        if let Err(e) = self.update_status_serial(|s| {
            s.herdr_target = target.cloned();
            s.state = HostState::Connected;
            s.detail.clear();
            s.spoke_id = Some(spoke_id.into());
            s.herdr_session = session.map(str::to_string).or(s.herdr_session.take());
            s.last_seen_ms = Some(now_ms());
            s.down_since_ms = None;
            Ok(())
        }) {
            eprintln!("could not save host status: {e:#}");
        }
    }
    /// A reply proves transport health only for this still-live connection's
    /// current owner binding and selected observation. It grants no controls.
    #[cfg(test)]
    fn observe_reply(&self, conn: &mut Conn) -> bool {
        let _writer = self.connection_checkpoint(conn);
        self.observe_reply_serial(conn)
    }
    // The child check and idle insertion belong to the same checkpoint as the
    // observation. A queued reply cannot outlive its relay or replace a newer
    // selected session between validation and caching.
    fn cache_reply(&self, mut conn: Conn) {
        let _writer = self.connection_checkpoint(&conn);
        if self.observe_reply_serial(&mut conn) {
            *self.idle.lock().unwrap() = Some(conn);
        }
    }
    fn connection_checkpoint(&self, conn: &Conn) -> std::sync::MutexGuard<'_, ()> {
        #[cfg(test)]
        if let Some(send) = self.checkpoint_reached.lock().unwrap().as_ref() {
            send.send(conn._child.id().unwrap()).unwrap();
        }
        #[cfg(not(test))]
        let _ = conn;
        self.status_writes.lock().unwrap()
    }
    fn observe_reply_serial(&self, conn: &mut Conn) -> bool {
        if !conn.is_live() {
            return false;
        }
        let Some(identity) = conn.identity.as_ref() else {
            return false;
        };
        if !self.current_identity(identity) {
            return false;
        }
        let checkpoint = {
            let mut status = self.status.lock().unwrap();
            if !Self::same_observation(&status, identity)
                || status.state == HostState::IdentityMismatch
            {
                identity.alive.store(false, Ordering::SeqCst);
                return false;
            }
            if status.state == HostState::Connected {
                status.last_seen_ms = Some(now_ms());
                return true;
            }
            status.state == HostState::Unreachable
        };
        if checkpoint {
            self.mark_ok_serial(
                &identity.spoke,
                Some(&identity.session),
                identity.target.as_ref(),
            );
        }
        true
    }
    // Both binding transitions and observation checkpoints hold status_writes.
    fn current_identity(&self, identity: &ConnectionIdentity) -> bool {
        let binding = self.pinned.lock().unwrap();
        !self.retired.load(Ordering::SeqCst)
            && identity.alive.load(Ordering::SeqCst)
            && binding.epoch == identity.epoch
            && binding.spoke.as_deref() == Some(identity.spoke.as_str())
    }
    fn same_observation(status: &LinkStatus, identity: &ConnectionIdentity) -> bool {
        status.spoke_id.as_deref() == Some(identity.spoke.as_str())
            && status.herdr_session.as_deref() == Some(identity.session.as_str())
    }
    fn connection_failed(&self, identity: &ConnectionIdentity, state: HostState, message: &str) {
        let _writer = self.status_writes.lock().unwrap();
        let current = self.current_identity(identity);
        identity.alive.store(false, Ordering::SeqCst);
        if !current {
            return;
        }
        let status = self.status();
        if status.state != HostState::IdentityMismatch && Self::same_observation(&status, identity)
        {
            self.mark_down_as_serial(state, message, None);
        }
    }
    #[cfg(test)]
    fn mark_down(&self, state: HostState, detail: &str) {
        self.mark_down_as(state, detail, None);
    }
    #[cfg(test)]
    fn mark_down_as(&self, state: HostState, detail: &str, observed: Option<&str>) {
        let _writer = self.status_writes.lock().unwrap();
        self.mark_down_as_serial(state, detail, observed);
    }
    fn mark_down_as_serial(&self, state: HostState, detail: &str, observed: Option<&str>) {
        if let Err(e) = self.update_status_serial(|s| {
            if s.down_since_ms.is_none()
                || (state == HostState::IdentityMismatch && s.state != HostState::IdentityMismatch)
            {
                s.outage += 1;
                s.down_since_ms = Some(now_ms());
            }
            s.state = state;
            s.detail = detail.into();
            if let Some(id) = observed {
                s.spoke_id = Some(id.into());
            }
            Ok(())
        }) {
            eprintln!("could not save host outage: {e:#}");
        }
    }

    async fn spawn(&self) -> Result<Conn, String> {
        let mut cmd = Command::new(&self.cfg.ssh_bin);
        if self.diagnostic_ssh {
            cmd.args(["-o", "StrictHostKeyChecking=yes", "-o", "UpdateHostKeys=no"]);
        }
        cmd.args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=8",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=2",
        ])
        .arg(&self.cfg.target)
        .arg(self.cfg.remote_command())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not run '{}': {e}", self.cfg.ssh_bin))?;
        let stdin = child.stdin.take().ok_or("no stdin for ssh")?;
        let out = BufReader::new(child.stdout.take().ok_or("no stdout for ssh")?);
        let stderr = Arc::new(Mutex::new(String::new()));
        if let Some(mut e) = child.stderr.take() {
            let sink = stderr.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 512];
                while let Ok(n) = e.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let mut s = sink.lock().unwrap();
                    if s.len() < 2000 {
                        s.push_str(&String::from_utf8_lossy(&buf[..n]));
                    }
                }
            });
        }
        Ok(Conn {
            hello: Value::Null,
            identity: None,
            alive: Arc::new(AtomicBool::new(true)),
            _child: child,
            stdin,
            out,
            stderr,
        })
    }

    /// One request/reply on `conn`. Errors are `Lost` once bytes may have gone.
    async fn roundtrip(
        conn: &mut Conn,
        req: &impl Serialize,
        timeout: Duration,
    ) -> Result<SpokeReply, String> {
        let mut line = serde_json::to_vec(req).map_err(|e| e.to_string())?;
        line.push(b'\n');
        let io = async {
            conn.stdin.write_all(&line).await?;
            conn.stdin.flush().await?;
            let mut reply = Vec::new();
            let n = (&mut conn.out)
                .take(MAX_FRAME + 1)
                .read_until(b'\n', &mut reply)
                .await?;
            if reply.len() as u64 > MAX_FRAME {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "spoke reply exceeds frame limit",
                ));
            }
            if n == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
            }
            Ok(reply)
        };
        let reply = match tokio::time::timeout(timeout, io).await {
            Err(_) => return Err(format!("{NO_REPLY} {timeout:?}")),
            Ok(Err(e)) => {
                // Give the stderr reader a moment to collect ssh's reason.
                tokio::time::sleep(Duration::from_millis(50)).await;
                let why = conn.stderr.lock().unwrap().trim().to_string();
                return Err(if why.is_empty() {
                    format!("connection lost: {e}")
                } else {
                    why
                });
            }
            Ok(Ok(r)) => r,
        };
        let reply =
            serde_json::from_slice(&reply).map_err(|e| format!("spoke sent invalid JSON: {e}"))?;
        conn.stderr.lock().unwrap().clear();
        Ok(reply)
    }

    /// Open a connection and check the spoke's identity. Once a Hello was
    /// answered, any outcome that is not an accept forgets the recorded
    /// protocol: it described a Hello that this handshake has superseded.
    async fn connect(&self) -> Result<Conn, CallErr> {
        let mut heard = None;
        let result = self.connect_checked(&mut heard).await;
        if let (Some(seq), true) = (heard, result.is_err()) {
            let mut accepted = self.accepted_protocol.lock().unwrap();
            if accepted.as_ref().is_some_and(|(_, _, at)| *at < seq) {
                *accepted = None;
            }
        }
        result
    }

    async fn connect_checked(&self, heard: &mut Option<u64>) -> Result<Conn, CallErr> {
        if self.retired.load(Ordering::SeqCst) {
            return Err(CallErr::Obsolete(
                "host configuration changed; no input sent".into(),
            ));
        }
        let epoch = self.pinned.lock().unwrap().epoch;
        let mut conn = self.spawn().await.map_err(CallErr::NotSent)?;
        let hello = match Self::roundtrip(&mut conn, &SpokeRequest::Hello, HELLO_TIMEOUT).await {
            Ok(r) => r,
            Err(e) => return Err(CallErr::NotSent(e)),
        };
        let seq = self.hello_seq.fetch_add(1, Ordering::SeqCst) + 1;
        *heard = Some(seq);
        let spoke_protocol = hello.data.get("protocol").and_then(Value::as_u64);
        if hello.ok && !crate::spoke::accepts_protocol(spoke_protocol) {
            return Err(CallErr::NotSent(format!(
                "the spoke speaks protocol {} ({}) but this hub needs protocol {} through {} ({}); \
                 upgrade Drover on the older of the hub and the spoke so both run the same version",
                spoke_protocol.map_or("unknown".to_string(), |v| v.to_string()),
                peer_build(&hello.data),
                crate::spoke::MIN_PROTOCOL,
                crate::spoke::PROTOCOL,
                crate::spoke::BUILD_LABEL
            )));
        }
        if !hello.ok
            || hello
                .data
                .get("herdr_session")
                .and_then(Value::as_str)
                .is_none_or(|s| s.is_empty())
        {
            return Err(CallErr::NotSent(
                "the spoke handshake is incompatible or incomplete".into(),
            ));
        }
        let spoke_id = hello
            .data
            .get("spoke_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| CallErr::NotSent("the spoke did not identify itself".into()))?;
        let session = hello
            .data
            .get("herdr_session")
            .and_then(Value::as_str)
            .map(str::to_string);
        let _writer = self.connection_checkpoint(&conn);
        if !conn.is_live() {
            return Err(CallErr::NotSent(
                "spoke relay exited during handshake".into(),
            ));
        }
        if self.pinned.lock().unwrap().epoch != epoch {
            return Err(CallErr::Obsolete(
                "owner binding changed during handshake".into(),
            ));
        }
        let pinned = self.pinned();
        match pinned {
            Some(p) if p != spoke_id => {
                let msg = format!(
                    "{} now answers as {spoke_id}, not the {p} it was bound to. Rebind to trust the new spoke.",
                    self.cfg.target
                );
                // Ordering: the status is marked IdentityMismatch here; the Err
                // then returns to `connect`, which clears `accepted_protocol` (this
                // Hello, heard at `heard`, is newer than the recorded one and was
                // not accepted). Between the two a reader can still see the
                // previous accepted protocol, but `spoke_protocol` only uses it to
                // word a refusal and never to admit or send anything, so the brief
                // window is harmless; the clear is not done here because `connect`
                // owns it for every non-accept outcome.
                self.mark_down_as_serial(HostState::IdentityMismatch, &msg, Some(&spoke_id));
                return Err(CallErr::NotSent(msg));
            }
            Some(_) => {}
            None => {
                if let Err(e) = (self.save_pin)(Some(&spoke_id)) {
                    return Err(CallErr::NotSent(format!(
                        "could not save the spoke identity: {e:#}"
                    )));
                }
                self.pinned.lock().unwrap().spoke = Some(spoke_id.clone());
            }
        }
        let target = hello_target(&hello.data);
        conn.identity = Some(ConnectionIdentity {
            target: target.clone(),
            spoke: spoke_id.clone(),
            session: session.clone().unwrap(),
            epoch,
            alive: conn.alive.clone(),
        });
        *self.accepted_protocol.lock().unwrap() =
            spoke_protocol.map(|protocol| (spoke_id.clone(), protocol, seq));
        self.mark_ok_serial(&spoke_id, session.as_deref(), target.as_ref());
        conn.hello = hello.data;
        Ok(conn)
    }

    async fn call_raw(
        &self,
        req: &SpokeRequest,
        action_id: Option<&str>,
        mutating: bool,
        timeout: Duration,
        expected_session: Option<&str>,
        expected_target: Option<&HerdrTarget>,
    ) -> Result<Value, CallErr> {
        let outgoing = Outgoing { req, action_id };
        if serde_json::to_vec(&outgoing)
            .map_err(|e| CallErr::NotSent(e.to_string()))?
            .len() as u64
            >= MAX_FRAME
        {
            return Err(CallErr::NotSent(
                "spoke request exceeds frame limit; no bytes sent".into(),
            ));
        }
        let taken = self.idle.lock().unwrap().take();
        let mut retry_idle_read = !mutating && taken.is_some();
        let mut conn = match taken {
            // A mutating call must not be the one to find a dead connection:
            // check it first, so a stale pipe is never mistaken for a lost reply.
            Some(mut c) if mutating => {
                match Self::roundtrip(&mut c, &SpokeRequest::Hello, HELLO_TIMEOUT).await {
                    Ok(hello)
                        if hello.ok
                            && crate::spoke::accepts_protocol(
                                hello.data.get("protocol").and_then(Value::as_u64),
                            )
                            && hello.data.get("spoke_id").and_then(Value::as_str)
                                == self.pinned().as_deref()
                            && hello.data.get("herdr_session").and_then(Value::as_str)
                                == c.identity.as_ref().map(|i| i.session.as_str())
                            && hello_target(&hello.data)
                                == c.identity.as_ref().and_then(|i| i.target.clone()) =>
                    {
                        c.hello = hello.data;
                        c
                    }
                    Ok(_) => {
                        if let Some(identity) = &c.identity {
                            self.connection_failed(
                                identity,
                                HostState::IdentityMismatch,
                                "the spoke identity or server session changed before control",
                            );
                        }
                        return Err(CallErr::Obsolete(
                            "spoke identity changed; control was not sent".into(),
                        ));
                    }
                    Err(_) => self.connect().await?,
                }
            }
            Some(c) => c,
            None => self.connect().await?,
        };
        loop {
            // Status is a UI observation shared by concurrent sockets. Only this
            // socket's handshake can authorize the bytes about to be transmitted.
            let identity = conn
                .identity
                .clone()
                .ok_or_else(|| CallErr::Obsolete("connection has no verified identity".into()))?;
            if !self.current_identity(&identity)
                || expected_session.is_some_and(|expected| identity.session != expected)
                || expected_target
                    .is_some_and(|expected| identity.target.as_ref() != Some(expected))
            {
                return Err(CallErr::Obsolete(
                    "the execution session changed before control; no control was sent".into(),
                ));
            }
            let needs_multi_cli = match req {
                SpokeRequest::PrepareRun { run } => run.cli != "claude",
                SpokeRequest::CreateTab { cli, .. } => cli.is_some(),
                SpokeRequest::StartAgent { kind, .. } => kind != "claude",
                _ => false,
            };
            // Authorize against the verified socket's Hello, never a
            // host-wide observation from a different connection.
            let capability = crate::spoke::MANAGED_MULTI_CLI;
            if needs_multi_cli
                && !conn.hello["capabilities"]
                    .as_array()
                    .is_some_and(|names| names.iter().any(|name| name.as_str() == Some(capability)))
            {
                let build = peer_build(&conn.hello);
                self.cache_reply(conn);
                return Err(CallErr::Remote(HerdrError::new(
                    "spoke_unsupported",
                    format!(
                        "the spoke ({build}) lacks {capability}; upgrade Drover on host {} and restart its spoke to launch Codex or OpenCode",
                        self.cfg.id
                    ),
                )));
            }
            return match Self::roundtrip(&mut conn, &outgoing, timeout).await {
                Ok(r) if r.ok => {
                    self.cache_reply(conn);
                    Ok(r.data)
                }
                Ok(r) => {
                    let mut error = r.error.unwrap_or(HerdrError {
                        kind: "unavailable".into(),
                        message: "the spoke reported a failure".into(),
                    });
                    // An older spoke cannot deserialize an operation added after
                    // its build. Name the disabled operation with its build and
                    // capabilities, read from a fresh Hello on the same socket.
                    let mut keep = true;
                    if let Some(op) = skew_reason(&error.kind, &error.message, req.op()) {
                        let hello =
                            match Self::roundtrip(&mut conn, &SpokeRequest::Hello, HELLO_TIMEOUT)
                                .await
                            {
                                Ok(h) => h.data,
                                Err(_) => {
                                    // A late or broken reply could desync the socket.
                                    keep = false;
                                    Value::Null
                                }
                            };
                        let capabilities = peer_capabilities(&hello);
                        error = HerdrError {
                            kind: "spoke_unsupported".into(),
                            message: format!(
                                "the spoke ({}; capabilities: {}) does not support `{op}`; \
                                 upgrade Drover on the spoke host to use it",
                                peer_build(&hello),
                                if capabilities.is_empty() {
                                    "none reported".to_string()
                                } else {
                                    capabilities.join(", ")
                                }
                            ),
                        };
                    }
                    if keep {
                        self.cache_reply(conn);
                    }
                    Err(CallErr::Remote(error))
                }
                // A timeout means the peer is slow, not that the cached pipe was
                // stale; retrying would double the caller's wait.
                Err(e) if retry_idle_read && !e.starts_with(NO_REPLY) => {
                    retry_idle_read = false;
                    drop(conn);
                    conn = self.connect().await?;
                    continue;
                }
                Err(e) => {
                    self.connection_failed(&identity, HostState::Unreachable, &e);
                    Err(CallErr::Lost(e))
                }
            };
        }
    }

    async fn call(
        &self,
        req: SpokeRequest,
        mutating: bool,
        timeout: Duration,
    ) -> Result<Value, HerdrError> {
        self.call_for(req, None, mutating, timeout, None, None)
            .await
    }
    async fn call_for(
        &self,
        req: SpokeRequest,
        action_id: Option<&str>,
        mutating: bool,
        timeout: Duration,
        expected_session: Option<&str>,
        expected_target: Option<&HerdrTarget>,
    ) -> Result<Value, HerdrError> {
        let epoch = self.pinned.lock().unwrap().epoch;
        match self
            .call_raw(
                &req,
                action_id,
                mutating,
                timeout,
                expected_session,
                expected_target,
            )
            .await
        {
            Err(CallErr::NotSent(m)) => {
                // A mismatch has already recorded its own state.
                let _writer = self.status_writes.lock().unwrap();
                let current_epoch = self.pinned.lock().unwrap().epoch;
                if current_epoch == epoch && self.status().state != HostState::IdentityMismatch {
                    self.mark_down_as_serial(HostState::Unreachable, &m, None);
                }
                Err(CallErr::NotSent(m).into_herdr())
            }
            Err(e) => Err(e.into_herdr()),
            Ok(v) => Ok(v),
        }
    }

    /// Exclude rebinding during concurrent controls and require the run's original spoke.
    async fn bound_call(
        &self,
        req: SpokeRequest,
        expected: &RequestIdentity<'_>,
        timeout: Duration,
    ) -> Result<Value, HerdrError> {
        self.bound_call_as(req, expected, timeout, true).await
    }

    /// As [`Self::bound_call`]; `mutating` is false for a read that changes nothing.
    async fn bound_call_as(
        &self,
        req: SpokeRequest,
        expected: &RequestIdentity<'_>,
        timeout: Duration,
        mutating: bool,
    ) -> Result<Value, HerdrError> {
        let _guard = self.controls.read().await;
        if expected.spoke.is_none() || self.pinned().as_deref() != expected.spoke {
            return Err(HerdrError {
                kind: "identity_mismatch".into(),
                message: "the run no longer belongs to this spoke".into(),
            });
        }
        // The owner's own request ID, without the journal prefix.
        let action = expected
            .id
            .strip_prefix(OWNER_PROMPT_PREFIX)
            .unwrap_or(expected.id);
        let action_id = req.is_run_step().then_some(action);
        let logged = action_id.map(|action| (req.op(), req.run_id(action).map(String::from)));
        let result = self
            .call_for(
                req,
                action_id,
                mutating,
                timeout,
                Some(expected.session),
                expected.target,
            )
            .await;
        if let Some((op, run)) = logged {
            crate::log::Event::request(
                "remote_request",
                result.is_ok(),
                op,
                action,
                run.as_deref(),
            )
            .host(&self.cfg.id)
            .emit();
        }
        result
    }

    pub async fn authentication(
        &self,
        target: &HerdrTarget,
        selection: crate::cli_auth::Selection,
        force: bool,
    ) -> Result<crate::cli_auth::Observation, HerdrError> {
        target.ensure_supported().map_err(|e| HerdrError {
            kind: "unsupported".into(),
            message: e.to_string(),
        })?;
        let cli = selection.cli.clone();
        let value = self
            .call_for(
                SpokeRequest::Authentication { selection, force },
                None,
                false,
                Duration::from_secs(5),
                Some(&target.session),
                Some(target),
            )
            .await?;
        let observation: crate::cli_auth::Observation = serde_json::from_value(value)
            .map_err(|_| bad("authentication status", "invalid normalized response"))?;
        if observation.target != *target
            || observation.cli != cli
            || observation.reason.len() > crate::cli_auth::MAX_REASON_BYTES
            || observation.context.len() > crate::cli_auth::MAX_CONTEXT_BYTES
            || observation.context_id.len() > 128
            || observation.version.as_ref().is_some_and(|v| v.len() > 32)
            || observation
                .executable
                .as_ref()
                .is_some_and(|p| p.len() > crate::MAX_PATH_BYTES)
        {
            return Err(bad(
                "authentication status",
                "mismatched or oversized normalized observation",
            ));
        }
        Ok(observation)
    }

    /// A read-only optional operation on the already configured route. Keep
    /// its target and connection pin checks, without journaling any input.
    pub async fn diagnostics(
        &self,
        target: &HerdrTarget,
        checkouts: Vec<String>,
    ) -> Result<Vec<crate::doctor::Check>, HerdrError> {
        target.ensure_supported().map_err(|e| HerdrError {
            kind: "unsupported".into(),
            message: e.to_string(),
        })?;
        let _guard = self.controls.read().await;
        let value = self
            .call_for(
                SpokeRequest::Diagnostics { checkouts },
                None,
                false,
                Duration::from_secs(25),
                Some(&target.session),
                Some(target),
            )
            .await?;
        let checks: Vec<crate::doctor::Check> =
            serde_json::from_value(value).map_err(|e| bad("diagnostic checks", e))?;
        if checks.len() > 64 || checks.iter().any(|c| c.target.as_ref() != Some(target)) {
            return Err(bad("diagnostic target", "mismatched or oversized report"));
        }
        Ok(checks)
    }

    /// The spoke's build label, from a fresh Hello; `None` if unreachable.
    pub async fn spoke_build(&self) -> Option<String> {
        self.call(SpokeRequest::Hello, false, HELLO_TIMEOUT)
            .await
            .ok()
            .map(|data| peer_build(&data))
    }

    /// Whether a fresh Hello names this capability; `None` if unreachable.
    pub async fn spoke_offers(&self, capability: &str) -> Option<bool> {
        let hello = self.call(SpokeRequest::Hello, false, HELLO_TIMEOUT).await;
        hello
            .ok()
            .map(|data| peer_capabilities(&data).iter().any(|n| n == capability))
    }

    /// The protocol in the last Hello this hub accepted from the spoke it is
    /// bound to; `None` if none was, or if that spoke has since been replaced
    /// or its Hello refused. It sends nothing: a call here must not change the host's
    /// state (a dropped link would mark it unreachable), and it is only used to
    /// word a refusal.
    pub fn spoke_protocol(&self) -> Option<u64> {
        let (spoke, protocol, _) = self.accepted_protocol.lock().unwrap().clone()?;
        (self.pinned().as_deref() == Some(spoke.as_str())).then_some(protocol)
    }

    /// Check the link; opens it if needed.
    pub async fn ping(&self) -> bool {
        self.call(SpokeRequest::Hello, false, HELLO_TIMEOUT)
            .await
            .is_ok()
    }

    pub async fn retire_agents(
        &self,
        identity: &RequestIdentity<'_>,
        run_ids: Vec<String>,
    ) -> Result<(), HerdrError> {
        self.bound_call(
            SpokeRequest::RetireAgents { run_ids },
            identity,
            CALL_TIMEOUT,
        )
        .await
        .map(|_| ())
    }

    pub async fn sync_agents(
        &self,
        identity: &RequestIdentity<'_>,
        acks: Vec<String>,
        answers: Vec<crate::remote_mcp::RemoteAnswer>,
        relay_replies: Vec<crate::remote_mcp::RelayReply>,
        after: u64,
    ) -> Result<crate::remote_mcp::RemoteSync, HerdrError> {
        let value = self
            .bound_call(
                SpokeRequest::SyncAgents {
                    acks,
                    answers,
                    after,
                    relays: crate::remote_mcp::HubRelays {
                        work: true,
                        messages: true,
                        waits: true,
                        withdrawals: true,
                    },
                    relay_replies,
                },
                identity,
                CALL_TIMEOUT,
            )
            .await?;
        serde_json::from_value(value).map_err(|e| bad("agent sync", e))
    }

    /// Open or reuse a Markview session on the spoke's host. The spoke judges the
    /// path, root and deny list there; a lost reply is retried only by reopening.
    pub async fn markview_open(
        &self,
        path: &str,
        review: bool,
        port: Option<u16>,
        session_id: &str,
        reuse: Option<crate::artifacts::MarkviewSession>,
    ) -> Result<crate::artifacts::RemoteOpen, HerdrError> {
        let value = self
            .call(
                SpokeRequest::MarkviewOpen {
                    path: path.into(),
                    review,
                    port,
                    session_id: session_id.into(),
                    reuse: reuse.map(Box::new),
                },
                true,
                MARKVIEW_TIMEOUT,
            )
            .await?;
        serde_json::from_value(value).map_err(|e| bad("Markview session", e))
    }
    pub async fn markview_check(
        &self,
        session: &crate::artifacts::MarkviewSession,
    ) -> Result<crate::artifacts::RemoteCheck, HerdrError> {
        let value = self
            .call(
                SpokeRequest::MarkviewCheck {
                    session: Box::new(session.clone()),
                },
                false,
                CALL_TIMEOUT,
            )
            .await?;
        serde_json::from_value(value).map_err(|e| bad("Markview check", e))
    }
    /// `stopped`, `gone` or `mismatch` (alive but not the recorded session; never signaled).
    pub async fn markview_stop(
        &self,
        session: &crate::artifacts::MarkviewSession,
    ) -> Result<String, HerdrError> {
        let value = self
            .call(
                SpokeRequest::MarkviewStop {
                    session: Box::new(session.clone()),
                },
                true,
                MARKVIEW_TIMEOUT,
            )
            .await?;
        value
            .get("outcome")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| bad("Markview stop", "no outcome"))
    }

    /// What the spoke recorded for `request_id`.
    pub async fn outcome(&self, request_id: &str) -> Result<Outcome, HerdrError> {
        let data = self
            .call(
                SpokeRequest::Outcome {
                    request_id: request_id.to_string(),
                },
                false,
                CALL_TIMEOUT,
            )
            .await?;
        Ok(parse_outcome(&data))
    }
}

/// The operation an older spoke could not deserialize, from its `bad_request`.
fn skew_reason(kind: &str, message: &str, sent: &str) -> Option<String> {
    if kind != "bad_request" {
        return None;
    }
    let rest = message.split_once("unknown variant `")?.1;
    let named = rest.split('`').next()?;
    // Only the operation the hub sent counts; a nested payload enum can emit
    // the same serde text for a different name.
    (!sent.is_empty() && named == sent).then(|| sent.to_string())
}

/// The peer's capability names from Hello: at most 16 printable names of at
/// most 32 characters each.
fn peer_capabilities(data: &Value) -> Vec<String> {
    data.get("capabilities")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(|n| {
                    n.chars()
                        .filter(|c| c.is_ascii_graphic())
                        .take(32)
                        .collect::<String>()
                })
                .filter(|n| !n.is_empty())
                .take(16)
                .collect()
        })
        .unwrap_or_default()
}

/// The peer's build label from Hello, bounded and stripped of control
/// everything but printable ASCII, spaces and the label separator (this drops
/// control, bidi and zero-width characters); an older spoke sends none.
pub(crate) fn peer_build(data: &Value) -> String {
    match data.get("build").and_then(Value::as_str) {
        Some(label) if !label.is_empty() => label
            .chars()
            .filter(|c| c.is_ascii_graphic() || *c == ' ' || *c == '·')
            .take(96)
            .collect(),
        _ => "unknown build".into(),
    }
}

fn hello_target(data: &Value) -> Option<HerdrTarget> {
    let target: HerdrTarget = serde_json::from_value(data.get("herdr_target")?.clone()).ok()?;
    (target.ensure_supported().is_ok()
        && Some(target.session.as_str()) == data.get("herdr_session").and_then(Value::as_str))
    .then_some(target)
}

const OWNER_PROMPT_PREFIX: &str = "owner-prompt:";

#[derive(Serialize)]
struct Outgoing<'a> {
    #[serde(flatten)]
    req: &'a SpokeRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    action_id: Option<&'a str>,
}

/// A remote operation's durable ID and the spoke to which it belongs.
pub struct RequestIdentity<'a> {
    pub target: Option<&'a HerdrTarget>,
    pub id: &'a str,
    pub spoke: Option<&'a str>,
    pub session: &'a str,
}

impl<'a> RequestIdentity<'a> {
    /// `id` acting on the host, spoke and Herdr target that `run` recorded.
    pub fn for_run(run: &'a crate::state::Run, id: &'a str) -> Self {
        Self {
            id,
            spoke: run.spoke_id.as_deref(),
            session: &run.herdr_session,
            target: run.herdr_target.as_ref(),
        }
    }
}

/// A Herdr session on this host or on a remote one.
#[derive(Clone)]
pub enum Herdr {
    Local(HerdrClient),
    Remote(Arc<Link>),
}

fn bad(what: &str, e: impl std::fmt::Display) -> HerdrError {
    HerdrError {
        kind: "bad_output".into(),
        message: format!("spoke sent an unexpected {what}: {e}"),
    }
}

impl Herdr {
    /// The Herdr session name, as last known.
    pub fn session(&self) -> String {
        match self {
            Herdr::Local(c) => c.session.clone(),
            Herdr::Remote(l) => l.status().herdr_session.unwrap_or_default(),
        }
    }

    pub fn target(&self) -> Option<HerdrTarget> {
        match self {
            Self::Local(c) => Some(c.target()),
            Self::Remote(l) => l.status().herdr_target,
        }
    }

    pub async fn panes(&self) -> Result<Vec<Pane>, HerdrError> {
        match self {
            Herdr::Local(c) => c.panes().await,
            Herdr::Remote(l) => {
                let v = l.call(SpokeRequest::Panes, false, CALL_TIMEOUT).await?;
                serde_json::from_value(v).map_err(|e| bad("pane list", e))
            }
        }
    }

    pub async fn create_tab(
        &self,
        identity: RequestIdentity<'_>,
        workspace: &str,
        cwd: &str,
        label: &str,
        cli: &str,
        opencode_config: Option<crate::mcp::OpenCodeConfig>,
    ) -> Result<NewTab, HerdrError> {
        match self {
            Herdr::Local(c) => {
                let env = crate::mcp::opencode_env(opencode_config.as_ref());
                c.create_tab(workspace, cwd, label, &env).await
            }
            Herdr::Remote(l) => {
                let v = l
                    .bound_call(
                        SpokeRequest::CreateTab {
                            request_id: identity.id.into(),
                            workspace: workspace.into(),
                            cwd: cwd.into(),
                            label: label.into(),
                            cli: (cli != "claude").then(|| cli.to_owned()),
                            opencode_config,
                        },
                        &identity,
                        CREATE_TAB_TIMEOUT,
                    )
                    .await?;
                tab_from(&v).ok_or_else(|| bad("tab", &v))
            }
        }
    }

    /// Whether this execution host's Herdr can create labelled workspaces.
    /// A remote spoke answers for its own Herdr; one older than PROTOCOL 6
    /// answers `spoke_unsupported`, which names its build.
    pub async fn probe_workspace_support(
        &self,
        identity: &RequestIdentity<'_>,
    ) -> Result<(), HerdrError> {
        match self {
            Herdr::Local(c) => c.probe_workspace_support().await,
            Herdr::Remote(l) => l
                .bound_call_as(SpokeRequest::WorkspaceProbe, identity, CALL_TIMEOUT, false)
                .await
                .map(|_| ()),
        }
    }

    /// Every workspace in the execution host's Herdr session, with its label.
    pub async fn workspaces(
        &self,
        identity: &RequestIdentity<'_>,
    ) -> Result<Vec<crate::herdr::Workspace>, HerdrError> {
        match self {
            Herdr::Local(c) => c.workspaces().await,
            Herdr::Remote(l) => {
                let v = l
                    .bound_call_as(SpokeRequest::Workspaces, identity, CALL_TIMEOUT, false)
                    .await?;
                serde_json::from_value(v).map_err(|e| bad("workspace list", e))
            }
        }
    }

    /// Create one background workspace. The identity's ID is the spoke's
    /// idempotency key, so a repeat can never create a second one. An error
    /// other than an explicit refusal says nothing about whether it exists.
    pub async fn create_workspace(
        &self,
        identity: &RequestIdentity<'_>,
        cwd: &str,
        label: &str,
    ) -> Result<crate::herdr::Workspace, HerdrError> {
        match self {
            Herdr::Local(c) => c.create_workspace(cwd, label).await,
            Herdr::Remote(l) => {
                let v = l
                    .bound_call(
                        SpokeRequest::CreateWorkspace {
                            request_id: identity.id.into(),
                            cwd: cwd.into(),
                            label: label.into(),
                        },
                        identity,
                        WORKSPACE_CREATE_TIMEOUT,
                    )
                    .await?;
                serde_json::from_value(v).map_err(|e| bad("workspace", e))
            }
        }
    }

    /// The spoke's protocol, when this is a remote host that answers.
    pub fn spoke_protocol(&self) -> Option<u64> {
        match self {
            Self::Local(_) => None,
            Self::Remote(link) => link.spoke_protocol(),
        }
    }
    pub(crate) async fn prepare_run(
        &self,
        run: &crate::state::Run,
    ) -> Result<crate::mcp::LaunchSetup, HerdrError> {
        match self {
            Self::Local(_) => Err(bad("prepare run", "local setup must use the hub")),
            Self::Remote(link) => {
                let action_id = format!("{}:prepare", run.id);
                let identity = RequestIdentity {
                    id: &action_id,
                    spoke: run.spoke_id.as_deref(),
                    session: &run.herdr_session,
                    target: run.herdr_target.as_ref(),
                };
                let value = link
                    .bound_call(
                        SpokeRequest::PrepareRun {
                            run: Box::new(run.clone()),
                        },
                        &identity,
                        CALL_TIMEOUT,
                    )
                    .await?;
                if run.cli == "claude" {
                    serde_json::from_value(value)
                        .map(|args| crate::mcp::LaunchSetup {
                            args,
                            opencode_config: None,
                        })
                        .map_err(|e| bad("MCP launch arguments", e))
                } else {
                    let setup: crate::mcp::LaunchSetup =
                        serde_json::from_value(value).map_err(|e| bad("MCP launch setup", e))?;
                    if (run.cli == "opencode") != setup.opencode_config.is_some() {
                        return Err(bad(
                            "MCP launch setup",
                            "OpenCode configuration does not match the CLI",
                        ));
                    }
                    Ok(setup)
                }
            }
        }
    }
    pub async fn prompt_run(
        &self,
        run: &crate::state::Run,
        prompt: &str,
    ) -> Result<(), HerdrError> {
        let pane = run
            .pane_id
            .as_deref()
            .ok_or_else(|| bad("run", "missing pane"))?;
        match self {
            Self::Local(c) => c.prompt(pane, prompt).await,
            Self::Remote(link) => {
                let request_id = format!("{}:initial-prompt", run.id);
                let identity = RequestIdentity {
                    id: &request_id,
                    spoke: run.spoke_id.as_deref(),
                    session: &run.herdr_session,
                    target: run.herdr_target.as_ref(),
                };
                link.bound_call(
                    SpokeRequest::PromptRun {
                        request_id: request_id.clone(),
                        run_id: run.id.clone(),
                        pane: pane.into(),
                        prompt: prompt.into(),
                    },
                    &identity,
                    // A 5s snapshot plus 5s prompt, with transport grace.
                    Duration::from_secs(15),
                )
                .await
                .map(|_| ())
            }
        }
    }
    /// The spoke's idempotency key for an owner prompt, kept apart from the
    /// other journalled operations so a request ID can never collide with one.
    pub fn owner_prompt_key(request_id: &str) -> String {
        format!("{OWNER_PROMPT_PREFIX}{request_id}")
    }

    /// Send one owner prompt to a remote run's pane. The spoke journals the
    /// key before typing, so a repeat can never type it twice. The reply is the
    /// pane's turn mark as the spoke typed, absent from an older spoke. A local
    /// run is sent by the hub itself, never through here.
    pub async fn owner_prompt(
        &self,
        run: &crate::state::Run,
        request_id: &str,
        prompt: &str,
    ) -> Result<Option<TurnMark>, HerdrError> {
        let pane = run
            .pane_id
            .as_deref()
            .ok_or_else(|| bad("run", "missing pane"))?;
        match self {
            Self::Local(_) => Err(bad("owner prompt", "a local prompt is sent by the hub")),
            Self::Remote(link) => {
                let key = Self::owner_prompt_key(request_id);
                let identity = RequestIdentity {
                    id: &key,
                    spoke: run.spoke_id.as_deref(),
                    session: &run.herdr_session,
                    target: run.herdr_target.as_ref(),
                };
                link.bound_call(
                    SpokeRequest::PromptRun {
                        request_id: key.clone(),
                        run_id: run.id.clone(),
                        pane: pane.into(),
                        prompt: prompt.into(),
                    },
                    &identity,
                    // A 5s snapshot plus 5s prompt, with transport grace.
                    Duration::from_secs(15),
                )
                .await
                .map(turn_mark_of)
            }
        }
    }
    pub async fn source_operation(
        &self,
        identity: RequestIdentity<'_>,
        operation: crate::planning::SourceOperation,
    ) -> Result<crate::planning::SourceReply, HerdrError> {
        match self {
            Self::Local(_) => {
                match tokio::time::timeout(SOURCE_TIMEOUT, crate::planning::execute(operation))
                    .await
                {
                    Ok(result) => result.map_err(crate::planning::source_error),
                    Err(_) => Err(HerdrError {
                        kind: "timeout".into(),
                        message: "source operation timed out; its outcome is uncertain".into(),
                    }),
                }
            }
            Self::Remote(link) => {
                let value = link
                    .bound_call(
                        SpokeRequest::Source { operation },
                        &identity,
                        SOURCE_TIMEOUT,
                    )
                    .await?;
                serde_json::from_value(value).map_err(|e| bad("source result", e))
            }
        }
    }

    pub async fn directory_exists(&self, path: &str) -> Result<bool, HerdrError> {
        match self {
            Self::Local(_) => {
                let path = path.to_owned();
                crate::bounded_filesystem(Duration::from_secs(10), move || {
                    std::path::Path::new(&path).is_dir()
                })
                .await
                .map_err(|e| HerdrError {
                    kind: "timeout".into(),
                    message: format!("directory preflight: {e}"),
                })
            }
            Self::Remote(l) => {
                let value = l
                    .call(
                        SpokeRequest::CheckDirectory { path: path.into() },
                        false,
                        CALL_TIMEOUT,
                    )
                    .await?;
                Ok(value.get("exists").and_then(Value::as_bool) == Some(true))
            }
        }
    }

    /// Create a checkout directory on this host. A spoke that predates
    /// `create-directory` answers `spoke_unsupported`.
    pub async fn create_directory(&self, path: &str, git_init: bool) -> Result<(), HerdrError> {
        match self {
            Self::Local(_) => crate::checkout_dir::create(path, git_init).await,
            Self::Remote(l) => l
                .call(
                    SpokeRequest::CreateDirectory {
                        path: path.into(),
                        git_init,
                    },
                    true,
                    CREATE_DIRECTORY_TIMEOUT,
                )
                .await
                .map(|_| ()),
        }
    }

    pub async fn find_tab_pane(&self, label: &str) -> Result<Option<NewTab>, HerdrError> {
        match self {
            Herdr::Local(c) => c.find_tab_pane(label).await,
            Herdr::Remote(l) => {
                let v = l
                    .call(
                        SpokeRequest::FindTabPane {
                            label: label.into(),
                        },
                        false,
                        CALL_TIMEOUT,
                    )
                    .await?;
                if v.is_null() {
                    return Ok(None);
                }
                Ok(Some(tab_from(&v).ok_or_else(|| bad("tab", &v))?))
            }
        }
    }

    pub async fn start_agent(
        &self,
        identity: RequestIdentity<'_>,
        name: &str,
        kind: &str,
        pane: &str,
        agent_args: &[String],
        ready_timeout: Duration,
    ) -> Result<(), HerdrError> {
        match self {
            Herdr::Local(c) => {
                c.start_agent(name, kind, pane, agent_args, ready_timeout)
                    .await
            }
            Herdr::Remote(l) => l
                .bound_call(
                    SpokeRequest::StartAgent {
                        request_id: identity.id.into(),
                        name: name.into(),
                        kind: kind.into(),
                        pane: pane.into(),
                        args: agent_args.to_vec(),
                        ready_timeout_ms: ready_timeout.as_millis() as u64,
                    },
                    &identity,
                    // Two 5s snapshots, start transport overhead (5s), and grace (5s).
                    ready_timeout.saturating_add(Duration::from_secs(20)),
                )
                .await
                .map(|_| ()),
        }
    }

    pub async fn resume_native(
        &self,
        identity: RequestIdentity<'_>,
        tab: &NewTab,
        native: &crate::continuation::NativeSession,
        session: &str,
        args: &[String],
    ) -> Result<(), HerdrError> {
        match self {
            Herdr::Local(client)
                if identity.target == Some(&client.target())
                    && identity.session == client.session =>
            {
                client.resume_native(tab, native, session, args).await
            }
            _ => Err(HerdrError {
                kind: "resume_refused".into(),
                message: "Native resume is unverified on this execution endpoint".into(),
            }),
        }
    }
    pub async fn read_agent(&self, pane: &str) -> Result<String, HerdrError> {
        match self {
            Herdr::Local(c) => c.read_agent(pane).await,
            Herdr::Remote(l) => {
                let v = l
                    .call(
                        SpokeRequest::ReadAgent { pane: pane.into() },
                        false,
                        CALL_TIMEOUT,
                    )
                    .await?;
                serde_json::from_value(v).map_err(|e| bad("screen", e))
            }
        }
    }

    /// What `pane` shows now. A spoke that predates the pane view answers
    /// `spoke_unsupported`, naming `read_screen`.
    pub async fn read_screen(
        &self,
        pane: &str,
        identity: RequestIdentity<'_>,
    ) -> Result<String, HerdrError> {
        match self {
            Herdr::Local(c) => c.read_screen(pane).await,
            Herdr::Remote(l) => {
                let v = l
                    .bound_call_as(
                        SpokeRequest::ReadScreen { pane: pane.into() },
                        &identity,
                        CALL_TIMEOUT,
                        false,
                    )
                    .await?;
                serde_json::from_value(v).map_err(|e| bad("screen", e))
            }
        }
    }

    /// [`HerdrClient::type_into`] on the pane's host. Sent to a spoke at most
    /// once: a lost reply leaves delivery uncertain.
    pub async fn type_into(
        &self,
        pane: &str,
        cli: &str,
        screen_identity: &str,
        text: &str,
        keys: &[String],
        identity: RequestIdentity<'_>,
    ) -> Result<(), HerdrError> {
        match self {
            Herdr::Local(c) => c.type_into(pane, cli, screen_identity, text, keys).await,
            Herdr::Remote(l) => l
                .bound_call(
                    SpokeRequest::PaneInput {
                        pane: pane.into(),
                        cli: cli.into(),
                        identity: screen_identity.into(),
                        text: text.into(),
                        keys: keys.to_vec(),
                    },
                    &identity,
                    PANE_INPUT_TIMEOUT,
                )
                .await
                .map(|_| ()),
        }
    }

    pub async fn focus_pane(
        &self,
        pane: &str,
        identity: RequestIdentity<'_>,
    ) -> Result<(), HerdrError> {
        match self {
            Herdr::Local(c) => c.focus_pane(pane).await,
            Herdr::Remote(l) => l
                .bound_call(
                    SpokeRequest::FocusPane { pane: pane.into() },
                    &identity,
                    CALL_TIMEOUT,
                )
                .await
                .map(|_| ()),
        }
    }

    /// Rename one tab in the execution host's Herdr (capability
    /// `herdr-tab-rename`). A spoke that predates it answers
    /// `spoke_unsupported`, naming `rename_tab`. Cosmetic: callers never fail on it.
    pub async fn rename_tab(
        &self,
        tab_id: &str,
        label: &str,
        identity: RequestIdentity<'_>,
    ) -> Result<(), HerdrError> {
        match self {
            Herdr::Local(c) => c.rename_tab(tab_id, label).await,
            Herdr::Remote(l) => l
                .bound_call_as(
                    SpokeRequest::RenameTab {
                        tab: tab_id.into(),
                        label: label.into(),
                    },
                    &identity,
                    CALL_TIMEOUT,
                    false,
                )
                .await
                .map(|_| ()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::write_script;
    #[test]
    fn the_remote_create_tab_budget_covers_the_spokes_three_herdr_steps() {
        // F2b #21: three 5 s steps must fit before the hub gives up.
        assert!(CREATE_TAB_TIMEOUT >= Duration::from_secs(3 * 5 + 2));
        assert!(CREATE_TAB_TIMEOUT > CALL_TIMEOUT);
    }
    fn config() -> RemoteConfig {
        RemoteConfig {
            id: "test".into(),
            target: "unused".into(),
            ssh_bin: "unused".into(),
            remote_drover: "unused".into(),
            spoke_socket: None,
        }
    }
    struct Peer {
        _dir: tempfile::TempDir,
        hello: std::path::PathBuf,
        held: std::path::PathBuf,
        release: std::path::PathBuf,
        config: RemoteConfig,
    }
    impl Peer {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let hello = dir.path().join("hello");
            let held = dir.path().join("held");
            let release = dir.path().join("release");
            let script = dir.path().join("ssh");
            write_script(
                &script,
                &format!(
                    r#"#!/bin/sh
hello=$(cat '{}')
while IFS= read -r line; do
 case "$line" in
 *'"op":"hello"'*) printf '%s\n' "$hello" ;;
 *'"request_id":"held"'*) touch '{}'; while [ ! -e '{}' ]; do sleep 0.01; done; exit 0 ;;
 *'"request_id":"slow-start"'*) sleep 11; printf '%s\n' '{{"ok":true,"data":null}}' ;;
 *'"request_id":"error"'*) printf '%s\n' '{{"ok":false,"error":{{"kind":"synthetic_operation_error","message":"synthetic failure"}}}}' ;;
 *'"request_id":"buffered"'*) printf '%s\n' '{{"ok":true,"data":null}}'; exit 0 ;;
 *) printf '%s\n' '{{"ok":true,"data":null}}' ;;
 esac
done
"#,
                    hello.display(),
                    held.display(),
                    release.display()
                ),
            );
            let mut cfg = config();
            cfg.ssh_bin = script.to_string_lossy().into_owned();
            let peer = Self {
                _dir: dir,
                hello,
                held,
                release,
                config: cfg,
            };
            peer.select("original", "session");
            peer
        }
        fn select(&self, spoke: &str, session: &str) {
            std::fs::write(&self.hello, serde_json::json!({"ok":true,"data":{"protocol":crate::spoke::PROTOCOL,"spoke_id":spoke,"herdr_session":session}}).to_string()).unwrap();
        }
        fn link(&self) -> Arc<Link> {
            Link::new(
                self.config.clone(),
                Some("original".into()),
                None,
                Box::new(|_| Ok(())),
                Box::new(|_| Ok(())),
            )
        }
    }
    #[test]
    fn a_dismissed_connection_outage_does_not_hide_a_new_identity_mismatch() {
        let link = Link::new(
            config(),
            Some("original".into()),
            None,
            Box::new(|_| Ok(())),
            Box::new(|_| Ok(())),
        );
        link.mark_down_as_serial(HostState::Unreachable, "offline", None);
        let outage = link.status().outage;
        link.dismiss(outage).unwrap();
        link.mark_down_as_serial(
            HostState::IdentityMismatch,
            "different spoke",
            Some("replacement"),
        );
        let status = link.status();
        assert_ne!(status.dismissed_outage, Some(status.outage));
        assert!(status.outage > outage);
    }
    #[test]
    fn unchanged_link_status_does_not_checkpoint() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let writes = Arc::new(AtomicUsize::new(0));
        let count = writes.clone();
        let link = Link::new(
            config(),
            None,
            None,
            Box::new(|_| Ok(())),
            Box::new(move |_| {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        );
        link.update_status(|_| Ok(())).unwrap();
        assert_eq!(writes.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn successful_replies_retire_old_ssh_stderr_before_a_later_drop() {
        let peer = Peer::new();
        let script = std::path::Path::new(&peer.config.ssh_bin);
        let original = std::fs::read_to_string(script).unwrap();
        write_script(
            script,
            &original.replacen(
                "#!/bin/sh\n",
                "#!/bin/sh\necho OLD_LOGIN_BANNER >&2; sleep 0.1\n",
                1,
            ),
        );
        let link = peer.link();
        assert!(link.ping().await);
        std::fs::write(&peer.release, "go").unwrap();
        let error = link
            .bound_call(
                SpokeRequest::Outcome {
                    request_id: "held".into(),
                },
                &RequestIdentity {
                    id: "held",
                    spoke: Some("original"),
                    session: "session",
                    target: None,
                },
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
        assert!(
            !error.message.contains("OLD_LOGIN_BANNER"),
            "stale ssh banner masked the failure: {error:?}"
        );
        assert!(error.message.contains("connection lost"), "{error:?}");
    }

    #[tokio::test]
    async fn remote_start_allows_snapshot_and_transport_overhead() {
        let peer = Peer::new();
        let link = peer.link();
        let herdr = Herdr::Remote(link);
        herdr
            .start_agent(
                RequestIdentity {
                    id: "slow-start",
                    spoke: Some("original"),
                    session: "session",
                    target: None,
                },
                "agent",
                "claude",
                "pane",
                &[],
                Duration::ZERO,
            )
            .await
            .expect("hub cut off spoke overhead before completion");
    }

    #[tokio::test]
    async fn a_dead_idle_connection_reconnects_without_opening_an_outage() {
        let peer = Peer::new();
        let link = peer.link();
        assert!(link.ping().await);
        let before = link.status().outage;
        let mut conn = link.idle.lock().unwrap().take().unwrap();
        conn._child.kill().await.unwrap();
        *link.idle.lock().unwrap() = Some(conn);
        assert!(
            link.ping().await,
            "read-only ping did not retry the stale connection"
        );
        assert_eq!(link.status().outage, before);
        assert_eq!(link.status().state, HostState::Connected);
    }

    #[tokio::test]
    async fn a_timed_out_read_on_a_cached_connection_is_not_retried_for_a_second_wait() {
        let peer = Peer::new();
        let link = peer.link();
        assert!(link.ping().await);
        assert!(link.idle.lock().unwrap().is_some());
        let started = std::time::Instant::now();
        let error = link
            .call(
                SpokeRequest::Outcome {
                    request_id: "held".into(),
                },
                false,
                Duration::from_millis(500),
            )
            .await
            .unwrap_err();
        std::fs::write(&peer.release, "go").unwrap();
        assert!(error.message.contains("no reply within"), "{error:?}");
        assert!(
            started.elapsed() < Duration::from_millis(900),
            "a timeout was retried on a fresh connection: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_long_control_does_not_queue_other_controls_but_rebind_waits() {
        let peer = Peer::new();
        let link = peer.link();
        assert!(link.ping().await);
        let worker = link.clone();
        let held = tokio::spawn(async move {
            worker
                .bound_call(
                    SpokeRequest::Outcome {
                        request_id: "held".into(),
                    },
                    &RequestIdentity {
                        id: "held",
                        spoke: Some("original"),
                        session: "session",
                        target: None,
                    },
                    Duration::from_secs(5),
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while !peer.held.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let result = tokio::time::timeout(
            Duration::from_millis(300),
            link.bound_call(
                SpokeRequest::Outcome {
                    request_id: "error".into(),
                },
                &RequestIdentity {
                    id: "other",
                    spoke: Some("original"),
                    session: "session",
                    target: None,
                },
                Duration::from_secs(2),
            ),
        )
        .await;
        // Rebinding still excludes in-flight controls, preserving the pin boundary.
        assert!(
            tokio::time::timeout(Duration::from_millis(50), link.rebind("original"))
                .await
                .is_err()
        );
        std::fs::write(&peer.release, "go").unwrap();
        held.await.unwrap().unwrap_err();
        assert_eq!(
            result
                .expect("another control queued behind the long call")
                .unwrap_err()
                .kind,
            "synthetic_operation_error"
        );
    }

    #[tokio::test]
    async fn a_cached_healthy_connection_recovers_after_a_parallel_connection_is_lost() {
        for remote_error in [false, true] {
            let peer = Peer::new();
            let slot: Arc<Mutex<std::sync::Weak<Link>>> = Arc::default();
            let callback_slot = slot.clone();
            let saved: Arc<Mutex<Vec<LinkStatus>>> = Arc::default();
            let callback_saved = saved.clone();
            let link = Link::new(
                peer.config.clone(),
                Some("original".into()),
                None,
                Box::new(|_| Ok(())),
                Box::new(move |status| {
                    let link = callback_slot.lock().unwrap().upgrade().unwrap();
                    let _ = link.status();
                    let _ = link.pinned();
                    callback_saved.lock().unwrap().push(status.clone());
                    Ok(())
                }),
            );
            *slot.lock().unwrap() = Arc::downgrade(&link);
            assert!(link.ping().await);
            let first = link.clone();
            let failed = tokio::spawn(async move { first.outcome("held").await });
            tokio::time::timeout(Duration::from_secs(5), async {
                while !peer.held.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert!(link.ping().await, "B is live and cached while A is held");
            std::fs::write(&peer.release, "drop A").unwrap();
            assert!(failed.await.unwrap().is_err());
            assert_eq!(link.status().state, HostState::Unreachable);
            if remote_error {
                assert_eq!(
                    link.outcome("error").await.unwrap_err().kind,
                    "synthetic_operation_error"
                );
            } else {
                assert!(link.ping().await);
            }
            let status = link.status();
            assert_eq!(status.state, HostState::Connected);
            assert_eq!(status.spoke_id.as_deref(), Some("original"));
            assert_eq!(status.herdr_session.as_deref(), Some("session"));
            assert!(status.down_since_ms.is_none());
            assert!(status.detail.is_empty());
            assert_eq!(
                saved.lock().unwrap().last(),
                Some(&status),
                "recovery is durably checkpointed without holding getter locks"
            );
        }
    }
    #[tokio::test]
    async fn retired_closed_or_rebound_connections_cannot_publish_delayed_health() {
        let peer = Peer::new();
        let link = peer.link();
        let mut retired = link.connect().await.unwrap();
        let identity = retired.identity.clone().unwrap();
        link.connection_failed(&identity, HostState::Unreachable, "observed EOF");
        assert!(
            !link.observe_reply(&mut retired),
            "a buffered reply cannot revive retired EOF evidence"
        );
        assert_eq!(link.status().state, HostState::Unreachable);
        let mut closed = link.connect().await.unwrap();
        Link::roundtrip(
            &mut closed,
            &SpokeRequest::Outcome {
                request_id: "buffered".into(),
            },
            CALL_TIMEOUT,
        )
        .await
        .unwrap();
        closed._child.wait().await.unwrap();
        link.mark_down(HostState::Unreachable, "closed relay");
        assert!(
            !link.observe_reply(&mut closed),
            "successful buffered data on a closed relay is not liveness"
        );
        assert_eq!(link.status().state, HostState::Unreachable);
        let mut old = link.connect().await.unwrap();
        let mut original_epoch = link.connect().await.unwrap();
        peer.select("replacement", "new-session");
        link.mark_down_as(
            HostState::IdentityMismatch,
            "replacement observed",
            Some("replacement"),
        );
        let mismatch = link.status();
        assert!(!link.observe_reply(&mut old));
        assert_eq!(
            link.status(),
            mismatch,
            "old success cannot clear a replacement observation"
        );
        link.rebind("replacement").await.unwrap();
        let rebound = link.status();
        assert!(!link.observe_reply(&mut old));
        link.connection_failed(
            old.identity.as_ref().unwrap(),
            HostState::Unreachable,
            "late failure",
        );
        assert_eq!(
            link.status(),
            rebound,
            "late old completion cannot overwrite a rebound peer"
        );
        // Rebinding back to the same logical identity still retires old sockets.
        peer.select("original", "session");
        link.mark_down_as(
            HostState::IdentityMismatch,
            "return observed",
            Some("original"),
        );
        link.rebind("original").await.unwrap();
        link.mark_down(HostState::Unreachable, "new outage");
        let before = link.status();
        assert!(original_epoch.alive.load(Ordering::SeqCst));
        assert!(!link.observe_reply(&mut original_epoch));
        assert_eq!(link.status(), before);
    }
    #[tokio::test]
    async fn other_session_replies_cannot_heal_the_selected_session_or_mismatch() {
        let peer = Peer::new();
        let link = peer.link();
        let old = link.connect().await.unwrap();
        peer.select("original", "new-session");
        let new = link.connect().await.unwrap();
        link.mark_down(HostState::Unreachable, "new session outage");
        let before = link.status();
        *link.idle.lock().unwrap() = Some(old);
        assert!(
            link.ping().await,
            "the completed old operation still succeeds"
        );
        assert_eq!(link.status(), before);
        assert!(
            link.idle.lock().unwrap().is_none(),
            "old session is not cached"
        );
        assert!(
            link.ping().await,
            "a fresh selected-session handshake recovers"
        );
        assert_eq!(link.status().state, HostState::Connected);
        assert_eq!(link.status().herdr_session.as_deref(), Some("new-session"));
        let mut new = new;
        link.mark_down(HostState::IdentityMismatch, "unresolved identity warning");
        let before = link.status();
        assert!(!link.observe_reply(&mut new));
        assert!(!new.alive.load(Ordering::SeqCst));
        assert_eq!(link.status(), before);
    }

    #[tokio::test]
    async fn queued_reply_connect_and_rebind_recheck_child_after_the_writer_gate() {
        for operation in ["reply", "connect", "rebind"] {
            let peer = Peer::new();
            let link = if operation == "connect" {
                Link::new(
                    peer.config.clone(),
                    None,
                    None,
                    Box::new(|_| Ok(())),
                    Box::new(|_| Ok(())),
                )
            } else {
                peer.link()
            };
            let conn = if operation == "reply" {
                Some(link.connect().await.unwrap())
            } else {
                None
            };
            if operation == "rebind" {
                peer.select("replacement", "new-session");
                link.mark_down_as(
                    HostState::IdentityMismatch,
                    "replacement",
                    Some("replacement"),
                );
            } else {
                link.mark_down(HostState::Unreachable, "outage before queued checkpoint");
            }
            let before = link.status();
            let pin = link.pinned();
            let epoch = link.pinned.lock().unwrap().epoch;
            let (send, recv) = std::sync::mpsc::channel();
            *link.checkpoint_reached.lock().unwrap() = Some(send);
            let writer = link.status_writes.lock().unwrap();
            let worker_link = link.clone();
            let worker = std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async {
                        match operation {
                            "reply" => {
                                worker_link.cache_reply(conn.unwrap());
                                worker_link.status().state == HostState::Connected
                            }
                            "connect" => worker_link.connect().await.is_ok(),
                            "rebind" => worker_link.rebind("replacement").await.is_ok(),
                            _ => unreachable!(),
                        }
                    })
            });
            // The checkpoint signal is emitted immediately before acquiring the
            // held writer. Reap only this fixture's direct child before letting
            // the observation proceed; no scheduler delay establishes ordering.
            let pid = recv.recv_timeout(Duration::from_secs(5)).unwrap() as libc::pid_t;
            unsafe {
                assert_eq!(libc::kill(pid, libc::SIGKILL), 0);
                let mut status = 0;
                let waited = libc::waitpid(pid, &mut status, 0);
                assert!(
                    waited == pid
                        || (waited == -1
                            && std::io::Error::last_os_error().raw_os_error()
                                == Some(libc::ECHILD))
                );
            }
            drop(writer);
            assert!(
                !worker.join().unwrap(),
                "{operation} cannot accept an exited relay"
            );
            assert_eq!(link.status(), before, "{operation} retains outage");
            assert_eq!(link.pinned(), pin, "{operation} retains pin");
            assert_eq!(link.pinned.lock().unwrap().epoch, epoch);
            assert!(link.idle.lock().unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn a_spoke_of_another_protocol_version_is_refused_with_an_upgrade_message() {
        // F2b #5: the handshake gate must name both versions and the remedy.
        assert_eq!(crate::spoke::PROTOCOL, 6);
        assert_eq!(crate::spoke::MIN_PROTOCOL, 5);
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ssh");
        for old in [4u32, 7] {
            write_script(
                &script,
                &format!(
                    r#"#!/bin/sh
while IFS= read -r line; do
 printf '%s\n' '{{"ok":true,"data":{{"protocol":{old},"spoke_id":"s","herdr_session":"demo"}}}}'
done
"#
                ),
            );
            let mut cfg = config();
            cfg.ssh_bin = script.to_string_lossy().into_owned();
            let link = Link::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())));
            let error = match link.connect().await {
                Err(CallErr::NotSent(message)) => message,
                _ => panic!("a protocol {old} spoke must be refused"),
            };
            assert!(
                error.contains(&format!("protocol {old}")) && error.contains("upgrade"),
                "{error}"
            );
        }
    }

    #[test]
    fn the_hub_accepts_protocol_5_and_6_and_nothing_else() {
        use crate::spoke::accepts_protocol;
        assert!(!accepts_protocol(None));
        assert!(!accepts_protocol(Some(4)));
        assert!(accepts_protocol(Some(5)));
        assert!(accepts_protocol(Some(6)));
        assert!(!accepts_protocol(Some(7)));
    }

    #[tokio::test]
    async fn the_skew_error_names_both_builds_and_bounds_untrusted_labels() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ssh");
        let long = "x".repeat(300);
        let cases: Vec<(String, String, &str)> = vec![
            (
                r#","build":"v0.1.0 · abc1234 · dirty build""#.into(),
                "abc1234 · dirty".into(),
                "4",
            ),
            ("".into(), "unknown build".into(), "4"),
            (format!(r#","build":"{long}""#), "x".repeat(96), "4"),
            (
                r#","build":"a\u0007b\u202Ec\u200Bd\u001b[31m""#.into(),
                "abcd[31m".into(),
                "4",
            ),
            ("".into(), "protocol unknown".into(), "null"),
        ];
        for (extra, expect, protocol) in cases {
            write_script(
                &script,
                &format!(
                    r#"#!/bin/sh
while IFS= read -r line; do
 printf '%s\n' '{{"ok":true,"data":{{"protocol":{protocol},"spoke_id":"s","herdr_session":"demo"{extra}}}}}'
done
"#
                ),
            );
            let mut cfg = config();
            cfg.ssh_bin = script.to_string_lossy().into_owned();
            let link = Link::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())));
            let error = match link.connect().await {
                Err(CallErr::NotSent(message)) => message,
                _ => panic!("a skewed spoke must be refused"),
            };
            assert!(error.contains(&expect), "{error}");
            assert!(error.contains(env!("DROVER_BUILD_LABEL")), "{error}");
            assert!(!error.contains(&"x".repeat(97)), "{error}");
            assert!(
                !error
                    .chars()
                    .any(|c| c.is_control() || c == '\u{202e}' || c == '\u{200b}'),
                "{error:?}"
            );
        }
    }

    #[tokio::test]
    async fn the_recorded_spoke_protocol_is_read_without_a_call_that_could_change_host_state() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ssh");
        let used = dir.path().join("used");
        let spawns = dir.path().join("spawns");
        let requests = dir.path().join("requests");
        // One relay answers the handshake and one ping, then exits; every later
        // relay is dead. The script counts every relay it starts and every
        // request it reads, so a probe of the link shows up as a count.
        write_script(
            &script,
            &format!(
                r#"#!/bin/sh
echo spawn >> {spawns:?}
[ -e {used:?} ] && exit 1
: > {used:?}
for _ in 1 2; do
 IFS= read -r line
 echo request >> {requests:?}
 printf '%s\n' '{{"ok":true,"data":{{"protocol":5,"spoke_id":"s","herdr_session":"demo"}}}}'
done
"#
            ),
        );
        let count = |path: &std::path::Path| {
            std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
        };
        let mut cfg = config();
        cfg.ssh_bin = script.to_string_lossy().into_owned();
        let link = Link::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())));
        assert_eq!(link.spoke_protocol(), None, "unknown before any Hello");
        assert!(link.ping().await);
        assert_eq!(link.spoke_protocol(), Some(5));
        assert_eq!((count(&spawns), count(&requests)), (1, 2));
        // The link has since dropped. Formatting a refusal must not probe it
        // (a failed probe would mark the host unreachable), so reading the
        // protocol starts no relay and sends no request.
        let before = link.status();
        assert_eq!(before.state, HostState::Connected);
        for _ in 0..3 {
            assert_eq!(link.spoke_protocol(), Some(5));
        }
        assert_eq!(
            (count(&spawns), count(&requests)),
            (1, 2),
            "spoke_protocol must not start a relay or send a request"
        );
        assert_eq!(link.status(), before);
        assert!(link.status().state != HostState::Unreachable);
    }

    /// A relay script whose first spawn answers as spoke `s` and every later
    /// one as spoke `t`, protocol 5 both times.
    fn replaced_spoke_script(dir: &std::path::Path) -> String {
        let script = dir.join("ssh");
        let count = dir.join("count");
        write_script(
            &script,
            &format!(
                r#"#!/bin/sh
n=$(cat {count:?} 2>/dev/null || echo 0)
echo $((n + 1)) > {count:?}
if [ "$n" -eq 0 ]; then id=s; else id=t; fi
while IFS= read -r line; do
 printf '%s\n' '{{"ok":true,"data":{{"protocol":5,"spoke_id":"'$id'","herdr_session":"demo"}}}}'
done
"#
            ),
        );
        script.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn a_refused_hello_from_a_replaced_spoke_forgets_the_recorded_protocol() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config();
        cfg.ssh_bin = replaced_spoke_script(dir.path());
        let link = Link::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())));
        assert!(link.ping().await);
        assert_eq!(link.spoke_protocol(), Some(5));
        // The next relay answers as another spoke: the Hello is refused, and
        // the protocol of the spoke that went away is not reported for it.
        link.idle.lock().unwrap().take();
        assert!(!link.ping().await);
        assert_eq!(link.status().state, HostState::IdentityMismatch);
        assert_eq!(link.spoke_protocol(), None);
    }

    /// A relay script whose first spawn answers a good Hello as spoke `s` and
    /// every later one with `later` as the reply body.
    fn then_script(dir: &std::path::Path, later: &str) -> String {
        let script = dir.join("ssh");
        let count = dir.join("count");
        write_script(
            &script,
            &format!(
                r#"#!/bin/sh
n=$(cat {count:?} 2>/dev/null || echo 0)
echo $((n + 1)) > {count:?}
if [ "$n" -eq 0 ]; then body='{{"protocol":5,"spoke_id":"s","herdr_session":"demo"}}'; else body='{later}'; fi
while IFS= read -r line; do
 printf '%s\n' '{{"ok":true,"data":'"$body"'}}'
done
"#
            ),
        );
        script.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn a_hello_without_a_spoke_id_forgets_the_recorded_protocol() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config();
        cfg.ssh_bin = then_script(dir.path(), r#"{"protocol":5,"herdr_session":"demo"}"#);
        let link = Link::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())));
        assert!(link.ping().await);
        assert_eq!(link.spoke_protocol(), Some(5));
        link.idle.lock().unwrap().take();
        assert!(!link.ping().await);
        assert_eq!(link.spoke_protocol(), None);
    }

    #[tokio::test]
    async fn a_hello_whose_pin_could_not_be_saved_forgets_the_recorded_protocol() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config();
        cfg.ssh_bin = then_script(
            dir.path(),
            r#"{"protocol":5,"spoke_id":"s","herdr_session":"demo"}"#,
        );
        let refuse = Arc::new(AtomicBool::new(false));
        let save = {
            let refuse = refuse.clone();
            Box::new(move |_: Option<&str>| {
                if refuse.load(Ordering::SeqCst) {
                    anyhow::bail!("disk full")
                }
                Ok(())
            })
        };
        let link = Link::new(cfg, None, None, save, Box::new(|_| Ok(())));
        assert!(link.ping().await);
        assert_eq!(link.spoke_protocol(), Some(5));
        // The owner binding is gone and the next pin cannot be written.
        link.pinned.lock().unwrap().spoke = None;
        refuse.store(true, Ordering::SeqCst);
        link.idle.lock().unwrap().take();
        assert!(!link.ping().await);
        // spoke_protocol also needs a pin, which this test removed; read the record.
        assert_eq!(*link.accepted_protocol.lock().unwrap(), None);
    }

    #[tokio::test]
    async fn a_refused_handshake_forgets_only_a_record_from_an_earlier_hello() {
        // Connects overlap on one Link: a refused handshake must not erase the
        // record a later, accepted Hello wrote while it was in flight.
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ssh");
        write_script(
            &script,
            r#"#!/bin/sh
while IFS= read -r line; do
 printf '%s\n' '{"ok":true,"data":{"protocol":4,"spoke_id":"s","herdr_session":"demo"}}'
done
"#,
        );
        let mut cfg = config();
        cfg.ssh_bin = script.to_string_lossy().into_owned();
        let link = Link::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())));
        // A record from an earlier Hello is dropped by the refusal.
        *link.accepted_protocol.lock().unwrap() = Some(("s".into(), 6, 0));
        assert!(link.connect().await.is_err());
        assert_eq!(*link.accepted_protocol.lock().unwrap(), None);
        // A record from a Hello answered after this attempt's own survives.
        *link.accepted_protocol.lock().unwrap() = Some(("s".into(), 6, u64::MAX));
        assert!(link.connect().await.is_err());
        assert_eq!(
            *link.accepted_protocol.lock().unwrap(),
            Some(("s".into(), 6, u64::MAX))
        );
    }

    #[tokio::test]
    async fn an_unreadable_hello_reply_leaves_the_recorded_protocol_alone() {
        // No Hello was answered, so nothing says the recorded one is wrong.
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ssh");
        let count = dir.path().join("count");
        write_script(
            &script,
            &format!(
                r#"#!/bin/sh
n=$(cat {count:?} 2>/dev/null || echo 0)
echo $((n + 1)) > {count:?}
[ "$n" -eq 0 ] || exit 1
while IFS= read -r line; do
 printf '%s\n' '{{"ok":true,"data":{{"protocol":5,"spoke_id":"s","herdr_session":"demo"}}}}'
done
"#
            ),
        );
        let mut cfg = config();
        cfg.ssh_bin = script.to_string_lossy().into_owned();
        let link = Link::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())));
        assert!(link.ping().await);
        link.idle.lock().unwrap().take();
        assert!(!link.ping().await);
        assert_eq!(link.spoke_protocol(), Some(5));
    }

    #[tokio::test]
    async fn a_rebound_link_does_not_report_the_protocol_of_the_spoke_it_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config();
        cfg.ssh_bin = replaced_spoke_script(dir.path());
        let link = Link::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())));
        assert!(link.ping().await);
        assert_eq!(link.spoke_protocol(), Some(5));
        link.mark_down_as(HostState::IdentityMismatch, "replaced", Some("t"));
        link.rebind("t").await.unwrap();
        assert_eq!(link.pinned().as_deref(), Some("t"));
        assert_eq!(
            link.spoke_protocol(),
            None,
            "the recorded protocol belongs to the old spoke"
        );
    }

    fn link_over(script: &std::path::Path) -> Arc<Link> {
        let mut cfg = config();
        cfg.ssh_bin = script.to_string_lossy().into_owned();
        Link::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())))
    }

    #[tokio::test]
    async fn pane_input_whose_reply_is_lost_is_sent_once_and_reads_as_uncertain() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ssh");
        let received = dir.path().join("received");
        write_script(
            &script,
            &format!(
                r#"#!/bin/sh
while IFS= read -r line; do
 case "$line" in
  *'"op":"hello"'*) printf '%s\n' '{{"ok":true,"data":{{"protocol":{},"spoke_id":"s","herdr_session":"demo"}}}}' ;;
  *) echo "$line" >> '{}'; exit 1 ;;
 esac
done
"#,
                crate::spoke::PROTOCOL,
                received.display()
            ),
        );
        let link = link_over(&script);
        // Leaves a cached connection, which a mutating call must not retry on.
        link.call(SpokeRequest::Hello, false, CALL_TIMEOUT)
            .await
            .unwrap();
        let error = Herdr::Remote(link)
            .type_into(
                "w1:p1",
                "claude",
                "identity",
                "y",
                &[],
                RequestIdentity {
                    id: "run_1:pane-input",
                    spoke: Some("s"),
                    session: "demo",
                    target: None,
                },
            )
            .await
            .expect_err("the reply never came");
        assert_eq!(error.kind, "link_lost");
        let lines = std::fs::read_to_string(&received).unwrap();
        assert_eq!(lines.lines().count(), 1, "{lines}");
    }

    /// The error `request` meets on a spoke that predates its operation.
    async fn refusal_from_a_spoke_without(request: SpokeRequest) -> HerdrError {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ssh");
        write_script(
            &script,
            &format!(
                r#"#!/bin/sh
while IFS= read -r line; do
 case "$line" in
  *'"op":"hello"'*) printf '%s\n' '{{"ok":true,"data":{{"protocol":{},"spoke_id":"s","herdr_session":"demo","build":"v0.1.0 · abc1234 · clean build","capabilities":["hello-build"]}}}}' ;;
  *) printf '%s\n' '{{"ok":false,"error":{{"kind":"bad_request","message":"bad request: unknown variant `{}`, expected one of `hello`"}}}}' ;;
 esac
done
"#,
                crate::spoke::PROTOCOL,
                request.op()
            ),
        );
        let op = request.op();
        let error = link_over(&script)
            .call(request, false, CALL_TIMEOUT)
            .await
            .expect_err("an older spoke does not know the operation");
        assert_eq!(error.kind, "spoke_unsupported");
        assert!(
            error.message.contains(&format!("`{op}`")),
            "{}",
            error.message
        );
        assert!(error.message.contains("abc1234"), "{}", error.message);
        assert!(error.message.contains("upgrade"), "{}", error.message);
        error
    }

    #[tokio::test]
    async fn a_spoke_without_tab_rename_gives_spoke_unsupported_naming_the_operation() {
        let error = refusal_from_a_spoke_without(SpokeRequest::RenameTab {
            tab: "w1:t1".into(),
            label: "x [run_1]".into(),
        })
        .await;
        assert!(!error.message.contains("herdr-tab-rename"));
    }

    #[tokio::test]
    async fn a_spoke_without_the_pane_view_gives_spoke_unsupported_naming_the_operation() {
        refusal_from_a_spoke_without(SpokeRequest::ReadScreen {
            pane: "w1:p1".into(),
        })
        .await;
    }

    #[tokio::test]
    async fn an_older_spokes_unknown_operation_reply_becomes_a_named_disabled_reason() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ssh");
        write_script(
            &script,
            &format!(
                r#"#!/bin/sh
while IFS= read -r line; do
 case "$line" in
  *'"op":"hello"'*) printf '%s\n' '{{"ok":true,"data":{{"protocol":{},"spoke_id":"s","herdr_session":"demo","build":"v0.1.0 · abc1234 · clean build","capabilities":["hello-build","a\u0007b"]}}}}' ;;
  *) printf '%s\n' '{{"ok":false,"error":{{"kind":"bad_request","message":"bad request: unknown variant `outcome`, expected one of `hello`"}}}}' ;;
 esac
done
"#,
                crate::spoke::PROTOCOL
            ),
        );
        let mut cfg = config();
        cfg.ssh_bin = script.to_string_lossy().into_owned();
        let link = Link::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())));
        let error = link.outcome("r1").await.expect_err("must be refused");
        assert_eq!(error.kind, "spoke_unsupported");
        for needed in [
            "outcome",
            "abc1234 · clean",
            "hello-build",
            "upgrade Drover on the spoke host",
        ] {
            assert!(error.message.contains(needed), "{}", error.message);
        }
        assert!(
            !error.message.chars().any(|c| c.is_control()),
            "{:?}",
            error.message
        );
        // A bad request of any other shape is not reinterpreted.
        assert_eq!(
            skew_reason("bad_request", "bad request: missing field `x`", "outcome"),
            None
        );
        assert_eq!(
            skew_reason("unavailable", "unknown variant `outcome`", "outcome"),
            None
        );
        // A nested payload enum with an unknown variant is not a missing operation.
        assert_eq!(
            skew_reason(
                "bad_request",
                "bad request: unknown variant `other`, expected one of `a`",
                "outcome"
            ),
            None
        );
        assert_eq!(
            skew_reason(
                "bad_request",
                "bad request: unknown variant `outcome`, expected one of `hello`",
                "outcome"
            ),
            Some("outcome".to_string())
        );
    }

    #[tokio::test]
    async fn a_failed_hello_on_the_skew_path_does_not_leave_the_socket_cached() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ssh");
        // The second Hello on one connection gets a broken reply, so the socket is suspect.
        write_script(
            &script,
            &format!(
                r#"#!/bin/sh
n=0
while IFS= read -r line; do
 case "$line" in
  *'"op":"hello"'*) n=$((n+1)); [ "$n" -ge 2 ] && {{ printf '%s\n' 'not json'; continue; }}; printf '%s\n' '{{"ok":true,"data":{{"protocol":{},"spoke_id":"s","herdr_session":"demo","build":"v0.1.0 · abc1234 · clean build"}}}}' ;;
  *) printf '%s\n' '{{"ok":false,"error":{{"kind":"bad_request","message":"bad request: unknown variant `outcome`, expected one of `hello`"}}}}' ;;
 esac
done
"#,
                crate::spoke::PROTOCOL
            ),
        );
        let mut cfg = config();
        cfg.ssh_bin = script.to_string_lossy().into_owned();
        let link = Link::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())));
        let error = link.outcome("r1").await.expect_err("must be refused");
        assert_eq!(error.kind, "spoke_unsupported");
        assert!(error.message.contains("unknown build"), "{}", error.message);
        assert!(
            link.idle.lock().unwrap().is_none(),
            "a socket with an unread or failed Hello must not be reused"
        );
    }

    #[test]
    fn peer_build_drops_control_and_format_characters_and_bounds_length() {
        let v = |s: &str| peer_build(&serde_json::json!({"build": s}));
        assert_eq!(v("a\u{202e}b\u{200b}c\u{2066}d\u{feff}e\n"), "abcde");
        assert_eq!(v(&"y".repeat(500)).chars().count(), 96);
        assert_eq!(v(""), "unknown build");
        assert_eq!(
            peer_build(&serde_json::json!({"build": 7})),
            "unknown build"
        );
    }

    #[tokio::test]
    async fn hello_fields_from_a_newer_spoke_and_their_absence_from_an_older_one_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ssh");
        for extra in [
            r#","build":"v9 · fffffff · clean build","capabilities":["x","y"],"future":{"a":1}"#,
            "",
        ] {
            write_script(
                &script,
                &format!(
                    r#"#!/bin/sh
while IFS= read -r line; do
 printf '%s\n' '{{"ok":true,"data":{{"protocol":{},"spoke_id":"s","herdr_session":"demo"{extra}}}}}'
done
"#,
                    crate::spoke::PROTOCOL
                ),
            );
            let mut cfg = config();
            cfg.ssh_bin = script.to_string_lossy().into_owned();
            let link = Link::new(cfg, None, None, Box::new(|_| Ok(())), Box::new(|_| Ok(())));
            assert!(link.connect().await.is_ok(), "hello extras must be ignored");
        }
    }

    #[tokio::test]
    async fn a_new_hello_reads_as_an_old_hubs_hello() {
        // The old hub's reads, written out: protocol as u64, spoke_id and
        // herdr_session as str, herdr_target as a HerdrTarget matching the session.
        let dir = tempfile::tempdir().unwrap();
        let spoke = crate::spoke::Spoke::open(
            dir.path(),
            crate::herdr::HerdrClient::new("herdr-unused", "demo"),
        )
        .unwrap();
        let reply = serde_json::to_value(spoke.handle(SpokeRequest::Hello).await).unwrap();
        assert_eq!(reply["ok"], true);
        let data = &reply["data"];
        assert_eq!(
            data.get("protocol").and_then(Value::as_u64),
            Some(crate::spoke::PROTOCOL as u64)
        );
        assert!(data
            .get("spoke_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty()));
        assert_eq!(
            data.get("herdr_session").and_then(Value::as_str),
            Some("demo")
        );
        let target: HerdrTarget =
            serde_json::from_value(data.get("herdr_target").unwrap().clone()).unwrap();
        assert!(target.ensure_supported().is_ok());
        assert_eq!(
            Some(target.session.as_str()),
            data.get("herdr_session").and_then(Value::as_str)
        );
        assert!(hello_target(data).is_some());
    }

    #[tokio::test]
    async fn interleaved_sockets_and_rebind_never_retarget_private_sync() {
        let dir = tempfile::tempdir().unwrap();
        let hello_path = dir.path().join("hello");
        let log = dir.path().join("received");
        let script = dir.path().join("ssh");
        write_script(
            &script,
            &format!(
                r#"#!/bin/sh
hello=$(cat '{}')
while IFS= read -r line; do
 case "$line" in
 *'"op":"hello"'*) printf '%s\n' "$hello" ;;
 *) printf '%s\n' "$line" >> '{}'; printf '%s\n' '{{"ok":true,"data":{{"events":[],"answer_receipts":[],"next":null}}}}' ;;
 esac
done
"#,
                hello_path.display(),
                log.display()
            ),
        );
        let hello = |spoke: &str, session: &str| {
            std::fs::write(&hello_path, serde_json::json!({"ok":true,"data":{"protocol":crate::spoke::PROTOCOL,"spoke_id":spoke,"herdr_session":session}}).to_string()).unwrap();
        };
        let mut cfg = config();
        cfg.ssh_bin = script.to_string_lossy().into_owned();
        let link = Link::new(
            cfg,
            Some("original".into()),
            None,
            Box::new(|_| Ok(())),
            Box::new(|_| Ok(())),
        );
        // Socket B stays open while a second socket's heartbeat observes A.
        hello("original", "B");
        assert!(link.ping().await, "{:?}", link.status());
        let b = link.idle.lock().unwrap().take().unwrap();
        let another_b = link.connect().await.unwrap();
        hello("original", "A");
        assert!(link.ping().await, "{:?}", link.status());
        let _a = link.idle.lock().unwrap().take().unwrap();
        assert_eq!(link.status().herdr_session.as_deref(), Some("A"));
        *link.idle.lock().unwrap() = Some(b);
        let expected_b = RequestIdentity {
            id: "selected",
            spoke: Some("original"),
            session: "B",
            target: None,
        };
        // B is authorized by B's handshake even though the display now says A.
        link.sync_agents(&expected_b, vec![], vec![], vec![], 0)
            .await
            .unwrap();
        let expected_a = RequestIdentity {
            session: "A",
            ..expected_b
        };
        let private = crate::remote_mcp::RemoteAnswer {
            batch_id: None,
            note: None,
            shared_note: None,
            run_id: "run".into(),
            question_id: "q".into(),
            answer: "private".into(),
        };
        assert!(
            link.idle.lock().unwrap().is_none(),
            "completed B is retired"
        );
        *link.idle.lock().unwrap() = Some(another_b);
        // The concurrent A heartbeat cannot authorize an A batch on socket B.
        assert!(link
            .sync_agents(&expected_a, vec![], vec![private.clone()], vec![], 0)
            .await
            .is_err());
        assert!(!std::fs::read_to_string(&log).unwrap().contains("private"));
        // Owner rebind occurs after selection but before private transmission.
        hello("replacement", "A");
        link.mark_down_as(
            HostState::IdentityMismatch,
            "replacement",
            Some("replacement"),
        );
        link.rebind("replacement").await.unwrap();
        assert!(link
            .sync_agents(&expected_a, vec![], vec![private], vec![], 0)
            .await
            .is_err());
        // An acknowledgment selected for the old spoke is equally immutable.
        assert!(link
            .sync_agents(
                &expected_a,
                vec!["old-event-private".into()],
                vec![],
                vec![],
                0
            )
            .await
            .is_err());
        assert!(link
            .retire_agents(&expected_a, vec!["run_retired_private".into()])
            .await
            .is_err());
        let received = std::fs::read_to_string(&log).unwrap();
        assert!(!received.contains("private"));
        assert_eq!(received.lines().count(), 1);
    }

    #[test]
    fn status_persistence_callback_can_read_status_without_lock_inversion() {
        let slot: Arc<Mutex<std::sync::Weak<Link>>> = Arc::default();
        let callback = slot.clone();
        let link = Link::new(
            config(),
            None,
            None,
            Box::new(|_| Ok(())),
            Box::new(move |_| {
                let link = callback.lock().unwrap().upgrade().unwrap();
                let _ = link.status();
                let _ = link.pinned();
                Ok(())
            }),
        );
        *slot.lock().unwrap() = Arc::downgrade(&link);
        let (send, recv) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            link.mark_down(HostState::Unreachable, "test outage");
            send.send(()).unwrap();
        });
        recv.recv_timeout(Duration::from_secs(2))
            .expect("status callback held the status lock");
    }
    #[test]
    fn a_stale_dismissal_cannot_clear_a_later_outage() {
        let link = Link::new(
            config(),
            None,
            None,
            Box::new(|_| Ok(())),
            Box::new(|_| Ok(())),
        );
        link.mark_down(HostState::Unreachable, "one");
        let old = link.status().outage;
        link.mark_ok("spoke", Some("session"));
        link.mark_down(HostState::Unreachable, "two");
        assert!(link.dismiss(old).is_err());
        assert_ne!(link.status().dismissed_outage, Some(link.status().outage));
    }
    #[tokio::test]
    async fn a_transmitting_socket_cannot_substitute_a_different_target() {
        let peer = Peer::new();
        let original = HerdrTarget::tui("session");
        let select = |target: &HerdrTarget| {
            std::fs::write(
                &peer.hello,
                serde_json::json!({"ok":true,"data":{
                    "protocol":crate::spoke::PROTOCOL,"spoke_id":"original",
                    "herdr_session":"session","herdr_target":target
                }})
                .to_string(),
            )
            .unwrap();
        };
        select(&original);
        let link = peer.link();
        assert!(link.ping().await);
        let identity = RequestIdentity {
            id: "private-sync",
            spoke: Some("original"),
            session: "session",
            target: Some(&original),
        };
        link.bound_call(SpokeRequest::Panes, &identity, CALL_TIMEOUT)
            .await
            .unwrap();
        let mut changed = original.clone();
        changed.socket = Some("/other/socket".into());
        select(&changed);
        // A reconnect to the same spoke/session now transmits to another target.
        *link.idle.lock().unwrap() = None;
        let error = link
            .bound_call(SpokeRequest::Panes, &identity, CALL_TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(error.kind, "identity_mismatch");
        // Even a fresh connection cannot rely on a different socket's shared status.
        *link.idle.lock().unwrap() = None;
        let error = link
            .bound_call(SpokeRequest::Panes, &identity, CALL_TIMEOUT)
            .await
            .unwrap_err();
        assert_eq!(error.kind, "identity_mismatch");
    }
}
