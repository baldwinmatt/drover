//! Hosts: where a Herdr session lives. `Local` runs the Herdr CLI directly;
//! `Remote` reaches a spoke over an SSH relay and verifies its identity.
//!
//! A call over the link ends one of three ways, and the difference matters
//! for launches: it was never sent (`host_unreachable`, a confirmed non-launch),
//! its reply was lost after sending (`link_lost`, an unknown outcome), or the
//! spoke answered with a Herdr error.

use crate::herdr::{HerdrClient, HerdrError, NewTab, Pane};
use crate::spoke::{parse_outcome, tab_from, Outcome, SpokeReply, SpokeRequest};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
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

struct Conn {
    _child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    stderr: Arc<Mutex<String>>,
}

pub type StatusSaver = Box<dyn Fn(&LinkStatus) -> anyhow::Result<()> + Send + Sync>;
pub type PinSaver = Box<dyn Fn(Option<&str>) -> anyhow::Result<()> + Send + Sync>;

/// An SSH relay to one spoke.
pub struct Link {
    pub cfg: RemoteConfig,
    status: Mutex<LinkStatus>,
    pinned: Mutex<Option<String>>,
    /// Idle connection. A call takes it, so a long launch never queues the
    /// polls behind it: they open another connection.
    idle: Mutex<Option<Conn>>,
    save_pin: PinSaver,
    save_status: StatusSaver,
    controls: tokio::sync::Mutex<()>,
}

enum CallErr {
    NotSent(String),
    Lost(String),
    Remote(HerdrError),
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
            pinned: Mutex::new(pinned),
            idle: Mutex::new(None),
            save_pin,
            save_status,
            controls: tokio::sync::Mutex::new(()),
        })
    }

    pub fn status(&self) -> LinkStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn is_connected(&self) -> bool {
        self.status.lock().unwrap().state == HostState::Connected
    }

    pub fn pinned(&self) -> Option<String> {
        self.pinned.lock().unwrap().clone()
    }

    /// Dismiss the warning for the current outage only.
    pub fn dismiss(&self) -> anyhow::Result<()> {
        let mut s = self.status.lock().unwrap();
        let previous = s.dismissed_outage;
        s.dismissed_outage = Some(s.outage);
        if let Err(e) = (self.save_status)(&s) {
            s.dismissed_outage = previous;
            return Err(e);
        }
        Ok(())
    }

    /// Forget the pinned identity so the next spoke to answer is trusted.
    pub async fn rebind(&self) -> anyhow::Result<()> {
        let _guard = self.controls.lock().await;
        (self.save_pin)(None)?;
        *self.pinned.lock().unwrap() = None;
        *self.idle.lock().unwrap() = None;
        let mut s = self.status.lock().unwrap();
        s.state = HostState::Connecting;
        s.detail = "rebinding: the next spoke to answer will be trusted".into();
        s.spoke_id = None;
        Ok(())
    }

    fn mark_ok(&self, spoke_id: &str, session: Option<&str>) {
        let mut s = self.status.lock().unwrap();
        s.state = HostState::Connected;
        s.detail = String::new();
        s.spoke_id = Some(spoke_id.to_string());
        s.herdr_session = session.map(str::to_string).or(s.herdr_session.take());
        s.last_seen_ms = Some(now_ms());
        s.down_since_ms = None;
        if let Err(e) = (self.save_status)(&s) {
            eprintln!("could not save host status: {e:#}");
        }
    }

    fn touch(&self) {
        self.status.lock().unwrap().last_seen_ms = Some(now_ms());
    }

    fn mark_down(&self, state: HostState, detail: &str) {
        let mut s = self.status.lock().unwrap();
        if s.down_since_ms.is_none() {
            s.outage += 1;
            s.down_since_ms = Some(now_ms());
        }
        s.state = state;
        s.detail = detail.to_string();
        if let Err(e) = (self.save_status)(&s) {
            eprintln!("could not save host outage: {e:#}");
        }
    }

    async fn spawn(&self) -> Result<Conn, String> {
        let mut cmd = Command::new(&self.cfg.ssh_bin);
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
            _child: child,
            stdin,
            out,
            stderr,
        })
    }

    /// One request/reply on `conn`. Errors are `Lost` once bytes may have gone.
    async fn roundtrip(
        conn: &mut Conn,
        req: &SpokeRequest,
        timeout: Duration,
    ) -> Result<SpokeReply, String> {
        let mut line = serde_json::to_vec(req).map_err(|e| e.to_string())?;
        line.push(b'\n');
        let io = async {
            conn.stdin.write_all(&line).await?;
            conn.stdin.flush().await?;
            let mut reply = String::new();
            let n = conn.out.read_line(&mut reply).await?;
            if n == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
            }
            Ok(reply)
        };
        let reply = match tokio::time::timeout(timeout, io).await {
            Err(_) => return Err(format!("no reply within {timeout:?}")),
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
        serde_json::from_str(&reply).map_err(|e| format!("spoke sent invalid JSON: {e}"))
    }

    /// Open a connection and check the spoke's identity.
    async fn connect(&self) -> Result<Conn, CallErr> {
        let mut conn = self.spawn().await.map_err(CallErr::NotSent)?;
        let hello = match Self::roundtrip(&mut conn, &SpokeRequest::Hello, HELLO_TIMEOUT).await {
            Ok(r) => r,
            Err(e) => return Err(CallErr::NotSent(e)),
        };
        if !hello.ok
            || hello.data.get("protocol").and_then(Value::as_u64)
                != Some(crate::spoke::PROTOCOL as u64)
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
        let pinned = self.pinned();
        match pinned {
            Some(p) if p != spoke_id => {
                let msg = format!(
                    "{} now answers as {spoke_id}, not the {p} it was bound to. Rebind to trust the new spoke.",
                    self.cfg.target
                );
                self.mark_down(HostState::IdentityMismatch, &msg);
                self.status.lock().unwrap().spoke_id = Some(spoke_id);
                return Err(CallErr::NotSent(msg));
            }
            Some(_) => {}
            None => {
                if let Err(e) = (self.save_pin)(Some(&spoke_id)) {
                    return Err(CallErr::NotSent(format!(
                        "could not save the spoke identity: {e:#}"
                    )));
                }
                *self.pinned.lock().unwrap() = Some(spoke_id.clone());
            }
        }
        self.mark_ok(&spoke_id, session.as_deref());
        Ok(conn)
    }

    async fn call_raw(
        &self,
        req: &SpokeRequest,
        mutating: bool,
        timeout: Duration,
    ) -> Result<Value, CallErr> {
        let taken = self.idle.lock().unwrap().take();
        let mut conn = match taken {
            // A mutating call must not be the one to find a dead connection:
            // check it first, so a stale pipe is never mistaken for a lost reply.
            Some(mut c) if mutating => {
                match Self::roundtrip(&mut c, &SpokeRequest::Hello, HELLO_TIMEOUT).await {
                    Ok(hello)
                        if hello.ok
                            && hello.data.get("protocol").and_then(Value::as_u64)
                                == Some(crate::spoke::PROTOCOL as u64)
                            && hello.data.get("spoke_id").and_then(Value::as_str)
                                == self.pinned().as_deref()
                            && hello.data.get("herdr_session").and_then(Value::as_str)
                                == self.status().herdr_session.as_deref() =>
                    {
                        c
                    }
                    Ok(_) => {
                        self.mark_down(
                            HostState::IdentityMismatch,
                            "the spoke identity or server session changed before control",
                        );
                        return Err(CallErr::NotSent(
                            "spoke identity changed; control was not sent".into(),
                        ));
                    }
                    Err(_) => self.connect().await?,
                }
            }
            Some(c) => c,
            None => self.connect().await?,
        };
        match Self::roundtrip(&mut conn, req, timeout).await {
            Ok(r) if r.ok => {
                self.touch();
                *self.idle.lock().unwrap() = Some(conn);
                Ok(r.data)
            }
            Ok(r) => {
                self.touch();
                *self.idle.lock().unwrap() = Some(conn);
                Err(CallErr::Remote(r.error.unwrap_or(HerdrError {
                    kind: "unavailable".into(),
                    message: "the spoke reported a failure".into(),
                })))
            }
            Err(e) => {
                self.mark_down(HostState::Unreachable, &e);
                Err(CallErr::Lost(e))
            }
        }
    }

    async fn call(
        &self,
        req: SpokeRequest,
        mutating: bool,
        timeout: Duration,
    ) -> Result<Value, HerdrError> {
        match self.call_raw(&req, mutating, timeout).await {
            Err(CallErr::NotSent(m)) => {
                // A mismatch has already recorded its own state.
                if self.status().state != HostState::IdentityMismatch {
                    self.mark_down(HostState::Unreachable, &m);
                }
                Err(CallErr::NotSent(m).into_herdr())
            }
            Err(e) => Err(e.into_herdr()),
            Ok(v) => Ok(v),
        }
    }

    /// Serialize a control with rebinding and require the run's original spoke.
    async fn bound_call(
        &self,
        req: SpokeRequest,
        expected: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, HerdrError> {
        let _guard = self.controls.lock().await;
        if expected.is_none() || self.pinned().as_deref() != expected {
            return Err(HerdrError {
                kind: "identity_mismatch".into(),
                message: "the run no longer belongs to this spoke".into(),
            });
        }
        self.call(req, true, timeout).await
    }

    /// Check the link; opens it if needed.
    pub async fn ping(&self) -> bool {
        self.call(SpokeRequest::Hello, false, HELLO_TIMEOUT)
            .await
            .is_ok()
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

/// A remote operation's durable ID and the spoke to which it belongs.
pub struct RequestIdentity<'a> {
    pub id: &'a str,
    pub spoke: Option<&'a str>,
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
        request_id: &str,
        workspace: &str,
        cwd: &str,
        label: &str,
        env: &[String],
        expected_spoke: Option<&str>,
    ) -> Result<NewTab, HerdrError> {
        match self {
            Herdr::Local(c) => c.create_tab(workspace, cwd, label, env).await,
            Herdr::Remote(l) => {
                let v = l
                    .bound_call(
                        SpokeRequest::CreateTab {
                            request_id: request_id.into(),
                            workspace: workspace.into(),
                            cwd: cwd.into(),
                            label: label.into(),
                        },
                        expected_spoke,
                        CALL_TIMEOUT,
                    )
                    .await?;
                tab_from(&v).ok_or_else(|| bad("tab", &v))
            }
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
                    identity.spoke,
                    ready_timeout + Duration::from_secs(10),
                )
                .await
                .map(|_| ()),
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

    pub async fn focus_pane(
        &self,
        pane: &str,
        expected_spoke: Option<&str>,
    ) -> Result<(), HerdrError> {
        match self {
            Herdr::Local(c) => c.focus_pane(pane).await,
            Herdr::Remote(l) => l
                .bound_call(
                    SpokeRequest::FocusPane { pane: pane.into() },
                    expected_spoke,
                    CALL_TIMEOUT,
                )
                .await
                .map(|_| ()),
        }
    }
}
