//! Verified conversation controls with durable, immutable input attempts.
use crate::herdr::{HerdrTarget, Pane};
use crate::state::{Run, RunStatus, Store};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Interrupt,
    Exit,
}
impl Action {
    /// Exit alone reaches an archived run: its process may still be live.
    pub fn reaches_archived_run(self) -> bool {
        self == Self::Exit
    }
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Sending,
    Submitted,
    Uncertain,
    Confirmed,
    NotSent,
}
impl Outcome {
    pub fn unsettled(self) -> bool {
        matches!(self, Self::Sending | Self::Submitted | Self::Uncertain)
    }
}
/// A fresh native observation has no authority over execution-endpoint identity.
/// Callers validate the recorded endpoint under the final state lock before
/// applying it. Unknown/replaced snapshots retain earlier native requests.
#[derive(Default)]
pub(crate) struct Observation {
    pub verified: bool,
    approval: Option<bool>,
    absent: bool,
    idle: bool,
}
impl Observation {
    pub fn of(run: &Run, panes: &[Pane], session: &str) -> Self {
        let instance = crate::verify::matching_instance(run, panes, session);
        let verified = crate::verify::verify(run, panes, session).state
            == crate::verify::VerificationState::Verified;
        let pane = instance.as_ref().ok().filter(|_| verified);
        let idle = pane.is_some_and(|p| matches!(p.agent_status.as_deref(), Some("idle" | "done")));
        let approval = pane.and_then(|p| match p.agent_status.as_deref() {
            Some("blocked") => Some(true),
            Some("idle" | "done") => Some(false),
            _ => None,
        });
        let absent = run.status == RunStatus::Running
            && run.agent_session.is_some()
            && (matches!(&instance, Err(v) if v.state == crate::verify::VerificationState::Gone)
                || crate::verify::cli_absent_in_recorded_terminal(run, panes, session));
        Self {
            verified,
            approval,
            absent,
            idle,
        }
    }
    pub fn absent(&self) -> bool {
        self.absent
    }
    /// Withhold an absence that is not yet confirmed. Everything else the
    /// observation saw (approval, idle, verification) is unaffected.
    pub fn withhold_absence(&mut self) {
        self.absent = false;
    }
    pub fn reconcile(&self, run: &mut Run) {
        run.observe_native_approval(self.approval);
        if self.absent && run.exited_ms.is_none() {
            run.exited_ms = Some(crate::state::now_ms());
        }
        let pinned = Identity::of(run, String::new());
        for attempt in &mut run.control_actions {
            let mut expected = pinned.clone();
            expected.cli_version = attempt.identity.cli_version.clone();
            expected.process = attempt.identity.process.clone();
            if !attempt.unsettled() || attempt.identity != expected {
                continue;
            }
            if attempt.action == Action::Interrupt && self.absent {
                attempt.observed_absent_ms = run.exited_ms;
                attempt.outcome = Outcome::Uncertain;
                attempt.detail = "Observed the same pinned native instance absent. Interrupt delivery remains unconfirmed; this request will never be resent".into();
                continue;
            }
            let detail = if attempt.action == Action::Exit && self.absent {
                Some("Observed agent absence; pending questions and claims retained")
            } else if attempt.action == Action::Interrupt
                && self.idle
                && !attempt.input_box_unverified
            {
                Some("Observed the same conversation idle after interrupt")
            } else {
                None
            };
            if let Some(detail) = detail {
                attempt.outcome = Outcome::Confirmed;
                attempt.detail = detail.into();
            }
        }
    }
    pub fn native_blocked(&self) -> bool {
        self.approval == Some(true)
    }
}

/// How long a first absent observation must stand before a second one confirms
/// it. The monitor polls every two seconds, so consecutive polls always satisfy
/// this, while two reads of one snapshot or of one transient gap do not.
pub const ABSENCE_CONFIRM_MS: u64 = 1_500;

/// In-memory pending absences (or returns), keyed by run. One absent snapshot is
/// never enough to record an exit: a transient missing pane or agent would otherwise
/// disable controls and enable the exited-shell archive proof for a live run.
/// Pending state is deliberately not persisted; a restart starts over.
pub struct AbsenceTracker {
    gap_ms: std::sync::atomic::AtomicU64,
    pending: std::sync::Mutex<std::collections::HashMap<String, u64>>,
}
impl Default for AbsenceTracker {
    fn default() -> Self {
        Self {
            gap_ms: ABSENCE_CONFIRM_MS.into(),
            pending: Default::default(),
        }
    }
}
impl AbsenceTracker {
    #[cfg(test)]
    pub fn with_gap_ms(&self, gap_ms: u64) {
        self.gap_ms
            .store(gap_ms, std::sync::atomic::Ordering::SeqCst);
    }
    /// Record one snapshot-level observation; true when the absence is confirmed.
    /// `snapshot_ok` is false when Herdr was unreadable, which neither confirms
    /// nor clears a pending absence. A present pane clears it.
    pub fn observe(&self, run_id: &str, absent: bool, snapshot_ok: bool, now_ms: u64) -> bool {
        let mut pending = self.pending.lock().unwrap();
        if !absent {
            if snapshot_ok {
                pending.remove(run_id);
            }
            return false;
        }
        let gap = self.gap_ms.load(std::sync::atomic::Ordering::SeqCst);
        match pending.get(run_id) {
            Some(first) if now_ms.saturating_sub(*first) >= gap => {
                pending.remove(run_id);
                true
            }
            Some(_) => false,
            None => {
                pending.insert(run_id.to_string(), now_ms);
                false
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Identity {
    pub host: String,
    pub spoke_id: Option<String>,
    pub target: Option<HerdrTarget>,
    pub pane_id: Option<String>,
    pub terminal_id: Option<String>,
    pub conversation: Option<String>,
    pub cli: String,
    pub cli_version: String,
    #[serde(default)]
    pub process: Option<crate::process_identity::ProcessIdentity>,
}
impl Identity {
    pub fn with_process(
        mut self,
        process: Option<crate::process_identity::ProcessIdentity>,
    ) -> Self {
        self.process = process;
        self
    }

    pub fn of(run: &Run, version: String) -> Self {
        Self {
            host: run.host.clone(),
            spoke_id: run.spoke_id.clone(),
            target: run.herdr_target.clone(),
            pane_id: run.pane_id.clone(),
            terminal_id: run.terminal_id.clone(),
            conversation: run.agent_session.clone(),
            cli: run.cli.clone(),
            cli_version: version,
            process: None,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
}
const MAX_CLIENT_TEXT: usize = 32;
const UNRECOGNISED: &str = "an unrecognised version";

/// One CLI whose native Exit was verified live, trusted by major version.
pub struct VerifiedClient {
    pub cli: &'static str,
    /// The CLI's name as shown to people.
    pub label: &'static str,
    /// What its MCP `initialize` reports as `clientInfo.name`.
    pub client_name: &'static str,
    /// The major version trusted: any `<major>.y.z` from this CLI is admitted
    /// (owner decision, ADR 0011).
    pub major: u64,
    /// The exact `clientInfo.version` the live check measured. A note for the
    /// docs and the tests, never a gate.
    pub measured_client_version: &'static str,
    /// How the measured version appears in the process proof
    /// ([`Identity::cli_version`]). A note, never a gate.
    pub measured_cli_version: &'static str,
    /// Around a version number, how the process proof records it.
    proof_prefix: &'static str,
    proof_suffix: &'static str,
}

/// The one table of trusted native CLIs. The MCP bridge, the version proof and
/// the Exit capability with its disabled reason all read it. A CLI is trusted by
/// its major version: a newer minor, patch or build of the same major passes
/// without a new acceptance run. A different major needs a new row.
pub const VERIFIED_CLIENTS: &[VerifiedClient] = &[
    VerifiedClient {
        cli: "claude",
        label: "Claude Code",
        client_name: "claude-code",
        major: 2,
        measured_client_version: "2.1.336",
        measured_cli_version: "2.1.336 (Claude Code)",
        proof_prefix: "",
        proof_suffix: " (Claude Code)",
    },
    VerifiedClient {
        cli: "codex",
        label: "Codex",
        client_name: "codex-mcp-client",
        major: 0,
        measured_client_version: "0.173.0",
        measured_cli_version: "codex-cli 0.173.0",
        proof_prefix: "codex-cli ",
        proof_suffix: "",
    },
    VerifiedClient {
        cli: "opencode",
        label: "OpenCode",
        client_name: "opencode",
        major: 2,
        measured_client_version: "2.4.2",
        measured_cli_version: "opencode v2.4.2",
        proof_prefix: "opencode v",
        proof_suffix: "",
    },
];

/// A reported version string, strictly: a canonical numeric core of at least
/// `major.minor` (digits and dots, no leading zeros, no trailing dot), then
/// nothing or a SemVer-style `-` or `+` tail of `[0-9A-Za-z.+_-]`, at most 32
/// characters in all. Anything else (`2.1.351abc`, `2.1.x`, `2.1.351 extra`, a
/// control character) is not a version. Returns the whole string and its major.
fn parse_version(text: &str) -> Option<(&str, u64)> {
    if text.len() > MAX_CLIENT_TEXT {
        return None;
    }
    let end = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (core, tail) = text.split_at(end);
    let parts: Vec<&str> = core.split('.').collect();
    let canonical = parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 9 && (*p == "0" || !p.starts_with('0')));
    let tail_ok = tail.is_empty()
        || (tail.len() >= 2
            && tail.starts_with(['-', '+'])
            && tail
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".+_-".contains(c)));
    (canonical && tail_ok)
        .then(|| parts[0].parse().ok().map(|major| (text, major)))
        .flatten()
}

/// The major version of a reported version string, or `None` when it is not one.
pub fn version_major(text: &str) -> Option<u64> {
    parse_version(text).map(|(_, major)| major)
}

impl VerifiedClient {
    /// The process-proof text for a reported version of this CLI.
    fn proof_text(&self, version: &str) -> String {
        format!("{}{}{}", self.proof_prefix, version, self.proof_suffix)
    }
}

/// Whether a process proof's `cli_version` text names a version of `cli` whose
/// major version is trusted. Only the "is this version allowed at all" decision:
/// the exact text is still what the identity checks compare.
pub fn trusted_proof_version(cli: &str, proof: &str) -> bool {
    VERIFIED_CLIENTS.iter().any(|v| {
        v.cli == cli
            && proof
                .strip_prefix(v.proof_prefix)
                .and_then(|rest| rest.strip_suffix(v.proof_suffix))
                .is_some_and(|version| version_major(version) == Some(v.major))
    })
}

/// Whether an executable named `name` under `claude/versions/` is a Claude Code
/// build: a bare version number of any major. Identification only: whether that
/// version is trusted is decided by [`ClientInfo::verified_version`].
pub fn is_claude_build_name(name: &str) -> bool {
    version_major(name).is_some()
}

/// Text from another process, fit to show in a reason, else `placeholder`.
fn sanitized_text(text: &str, placeholder: &str) -> String {
    if !text.trim().is_empty()
        && text.chars().count() <= MAX_CLIENT_TEXT
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-+_ ".contains(c))
    {
        text.to_owned()
    } else {
        placeholder.to_owned()
    }
}

/// The name the owner knows `cli` by.
fn cli_label(cli: &str) -> &str {
    VERIFIED_CLIENTS
        .iter()
        .find(|v| v.cli == cli)
        .map_or(cli, |v| v.label)
}

impl ClientInfo {
    /// The process-proof text for this client when it is a trusted version of
    /// `cli` (same client name, trusted major), recording the version it reported.
    pub fn verified_version(&self, cli: &str) -> Option<String> {
        let (version, major) = parse_version(&self.version)?;
        VERIFIED_CLIENTS
            .iter()
            .find(|v| v.cli == cli && v.client_name == self.name && major == v.major)
            .map(|v| v.proof_text(version))
    }

    /// The client's own text is never shown as reported: a name or version
    /// longer than 32 characters, or with anything but ASCII letters, digits
    /// and `.-+_ `, is replaced by `UNRECOGNISED`. Applied when it is first
    /// recorded and again before it is worded into a reason.
    pub fn sanitized(&self) -> Self {
        Self {
            name: sanitized_text(&self.name, UNRECOGNISED),
            version: sanitized_text(&self.version, UNRECOGNISED),
        }
    }

    /// Why a control is off for a CLI whose reported version is not a trusted
    /// major: the version it reported, the major Drover trusts and what the owner
    /// can do now.
    pub fn unverified_reason(&self, cli: &str, action: Action) -> String {
        let seen = self.sanitized();
        let entry = VERIFIED_CLIENTS.iter().find(|v| v.cli == cli);
        let label = cli_label(cli);
        let (off, verb) = match action {
            Action::Exit => ("Exit", "exit it"),
            Action::Interrupt => ("Interrupt", "interrupt it"),
        };
        let remedy = format!(
            "Open the pane to {verb} there, or Archive the run to clear it (Archive closes nothing)."
        );
        // A client of another name is a name problem, whatever version it reports.
        if let Some(v) = entry.filter(|v| v.client_name != self.name) {
            let reported = if seen.name == UNRECOGNISED {
                format!("{label} reported {UNRECOGNISED} as its client name")
            } else {
                format!("{label} reported the client name {}", seen.name)
            };
            return format!(
                "{off} is off: {reported}, but Drover verified only the client name {}. {remedy}",
                v.client_name
            );
        }
        let trusted = entry.map_or_else(|| "no version".to_string(), |v| format!("{}.x", v.major));
        let reported = if seen.version == UNRECOGNISED {
            format!("{label} reported {UNRECOGNISED}")
        } else {
            format!("{label} reported version {}", seen.version)
        };
        format!(
            "{off} is off: {reported}, but Drover trusts {label} {trusted} (any minor or patch of that major version). {remedy}"
        )
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientHello {
    pub run_id: String,
    pub client: ClientInfo,
    pub bridge: crate::process_identity::ProcessIdentity,
    pub native: crate::process_identity::ProcessIdentity,
    pub pane_id: String,
}
#[derive(Debug, Clone)]
pub struct VersionProof {
    run_id: String,
    identity: Identity,
    client: ClientInfo,
    bridge_executable: String,
}
// The input methods were measured on macOS only. Process introspection on
// another OS is useful evidence, but cannot authorize an unmeasured method.
// Production always supplies the compile-time host OS; callers cannot override it.
fn measured_platform(os: &str) -> bool {
    os == "macos"
}
impl VersionProof {
    pub fn bind(
        hello: ClientHello,
        run: &Run,
        peer_pid: u32,
        peer_uid: u32,
        bridge_executable: &str,
    ) -> Result<Self> {
        ensure!(
            measured_platform(std::env::consts::OS),
            "Native controls have not been live-verified on this operating system"
        );
        ensure!(
            run.host == crate::state::LOCAL_HOST && !run.adopted && run.exited_ms.is_none(),
            "No current launched local native instance"
        );
        ensure!(
            hello.run_id == run.id
                && Some(&hello.pane_id) == run.pane_id.as_ref()
                && run.agent_session.is_some(),
            "MCP client has no verified association with the pinned native conversation"
        );
        ensure!(
            hello.bridge.pid == peer_pid
                && hello.bridge.uid == peer_uid
                && hello.native.uid == peer_uid
                && hello.bridge.parent == hello.native.pid,
            "MCP peer does not belong to this native process"
        );
        ensure!(
            hello.bridge.executable == bridge_executable,
            "MCP metadata did not come from this Drover bridge executable"
        );
        hello.bridge.ensure_current()?;
        let hub = crate::process_identity::ProcessIdentity::current()?;
        ensure!(
            hello.bridge.image.same_file(&hub.image),
            "MCP metadata came from a different Drover executable image"
        );
        ensure!(
            hello.native.native_kind() == Some(run.cli.as_str()),
            "MCP parent is not the recorded native CLI"
        );
        hello.native.ensure_foreground(bridge_executable)?;
        let version = hello
            .client
            .verified_version(&run.cli)
            .context("Native MCP client name/version has not been live-verified")?;
        Ok(Self {
            run_id: run.id.clone(),
            identity: Identity::of(run, version).with_process(Some(hello.native)),
            client: hello.client,
            bridge_executable: bridge_executable.into(),
        })
    }
    pub fn identity(&self) -> &Identity {
        &self.identity
    }
    pub fn valid_for(&self, run: &Run) -> Result<()> {
        let process = self
            .identity
            .process
            .as_ref()
            .context("No native process proof")?;
        ensure!(
            self.identity
                == Identity::of(run, self.identity.cli_version.clone())
                    .with_process(Some(process.clone())),
            "Native conversation, terminal or target changed"
        );
        ensure!(
            run.host == crate::state::LOCAL_HOST && !run.adopted && run.exited_ms.is_none(),
            "No current launched local native instance"
        );
        process.ensure_foreground(&self.bridge_executable)
    }
    pub fn conflicts_with(&self, other: &Self) -> bool {
        self.identity.process == other.identity.process && self.client != other.client
    }
}
#[derive(Debug, Clone)]
struct SeenClient {
    client: ClientInfo,
    pane_id: Option<String>,
    terminal_id: Option<String>,
}
#[derive(Default)]
pub struct VersionRegistry {
    proofs: std::collections::HashMap<String, VersionProof>,
    /// The version a run's CLI reported when it is not in [`VERIFIED_CLIENTS`].
    /// It grants nothing; it only lets the disabled reason name that version.
    unverified: std::collections::HashMap<String, SeenClient>,
    /// The CLI process a run's bridge last reported from. It grants nothing; it
    /// only lets the disabled reason name what else shares its terminal.
    natives: std::collections::HashMap<String, crate::process_identity::ProcessIdentity>,
    conflicts: std::collections::HashSet<crate::process_identity::ProcessIdentity>,
}
impl VersionRegistry {
    /// Remember what an unverified client reported for this run, bound to the
    /// pane and terminal it reported from.
    pub fn observe_unverified(&mut self, run: &Run, client: &ClientInfo) {
        self.unverified.insert(
            run.id.clone(),
            SeenClient {
                client: client.sanitized(),
                pane_id: run.pane_id.clone(),
                terminal_id: run.terminal_id.clone(),
            },
        );
    }
    /// What an unverified client reported, only while the run is still in the
    /// pane and terminal it reported from. A hello can arrive before the run's
    /// pane or terminal is recorded: an unset one is "not yet bound" and binds
    /// to the run's value when it appears. Once both sides are set and differ,
    /// the entry is dropped.
    pub fn unverified(&mut self, run: &Run) -> Option<ClientInfo> {
        let seen = self.unverified.get_mut(&run.id)?;
        let fits = |kept: &mut Option<String>, now: &Option<String>| match (kept.as_ref(), now) {
            (Some(kept), Some(now)) => kept == now,
            (None, Some(now)) => {
                *kept = Some(now.clone());
                true
            }
            (_, None) => true,
        };
        let pane = fits(&mut seen.pane_id, &run.pane_id);
        let terminal = fits(&mut seen.terminal_id, &run.terminal_id);
        if pane && terminal {
            Some(seen.client.clone())
        } else {
            self.unverified.remove(&run.id);
            None
        }
    }
    /// Remember the CLI process a run's bridge reported from.
    pub fn observe_native(
        &mut self,
        run_id: &str,
        native: crate::process_identity::ProcessIdentity,
    ) {
        self.natives.insert(run_id.into(), native);
    }
    /// The process last given to [`Self::observe_native`] for this run.
    pub fn native(&self, run_id: &str) -> Option<crate::process_identity::ProcessIdentity> {
        self.natives.get(run_id).cloned()
    }
    pub fn observe(&mut self, proof: VersionProof) {
        self.unverified.remove(&proof.run_id);
        let id = proof.identity.process.as_ref().expect("bound process");
        if self.conflicts.contains(id) {
            return;
        }
        if self
            .proofs
            .get(&proof.run_id.clone())
            .is_some_and(|old| old.conflicts_with(&proof))
        {
            self.conflicts.insert(id.clone());
            self.proofs.remove(&proof.run_id.clone());
            return;
        }
        self.proofs.insert(proof.run_id.clone(), proof);
    }
    pub fn get(&self, run: &Run) -> Option<VersionProof> {
        self.proofs
            .get(&run.id)
            .filter(|proof| proof.valid_for(run).is_ok())
            .cloned()
    }
    /// Forget runs that no longer exist. Takes their ids so a caller need not
    /// hold the store while it holds this registry.
    pub fn retain_runs(&mut self, ids: &std::collections::HashSet<String>) {
        self.proofs.retain(|id, _| ids.contains(id));
        self.unverified.retain(|id, _| ids.contains(id));
        self.natives.retain(|id, _| ids.contains(id));
        self.conflicts.retain(|process| {
            crate::process_identity::ProcessIdentity::read(process.pid)
                .is_ok_and(|live| live == *process)
        });
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Attempt {
    pub request_id: String,
    pub action: Action,
    pub identity: Identity,
    pub method: String,
    pub outcome: Outcome,
    pub at_ms: u64,
    pub detail: String,
    #[serde(default)]
    pub owner_confirmed_running_ms: Option<u64>,
    #[serde(default)]
    pub observed_absent_ms: Option<u64>,
    /// Set on a Claude Code Interrupt until its input box is known not to hold
    /// the returned prompt. Seeing the conversation idle does not confirm it.
    #[serde(default)]
    pub input_box_unverified: bool,
}
impl Attempt {
    pub fn unsettled(&self) -> bool {
        self.outcome.unsettled()
            && self.owner_confirmed_running_ms.is_none()
            && self.observed_absent_ms.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capability {
    pub enabled: bool,
    pub method: Option<String>,
    pub reason: String,
}
impl Capability {
    fn disabled(reason: impl Into<String>) -> Self {
        Self {
            enabled: false,
            method: None,
            reason: reason.into(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct View {
    pub auto_close: crate::auto_close::State,
    pub identity: Identity,
    pub interrupt: Capability,
    pub exit: Capability,
    pub attempts: Vec<Attempt>,
    pub exited_ms: Option<u64>,
    pub claimed_work: bool,
    pub exited_approval_pending: bool,
    pub native_request_pending: bool,
    /// An Exit was sent but no verified exit followed within [`EXIT_WAIT_MS`]:
    /// the pane stays open and the run live.
    #[serde(default)]
    pub exit_unconfirmed: bool,
}

/// Why a control is off while other processes share the CLI's foreground
/// terminal. Reconnecting the MCP server cannot help, so it is not suggested.
fn extras_reason(cli: &str, action: Action, extras: &[String]) -> String {
    const NAMED: usize = 3;
    let label = cli_label(cli);
    let mut names = extras
        .iter()
        .take(NAMED)
        .map(|name| sanitized_text(name, "an unrecognised program"))
        .collect::<Vec<_>>()
        .join(", ");
    if extras.len() > NAMED {
        names.push_str(" and others");
    }
    let (off, remedy) = match action {
        Action::Exit => ("Exit", "use /exit"),
        Action::Interrupt => ("Interrupt", "press Escape"),
    };
    format!(
        "{off} is off: {label}'s terminal is also running {names}, so Drover cannot verify the CLI while they run. Open the pane and {remedy} there"
    )
}

const INTERRUPT_UNMEASURED: &str =
    "Interrupt is enabled for Claude Code and Codex only; open the pane";

/// What Interrupt sends to `cli`, for the CLIs it was measured on. OpenCode's
/// is left out: its MCP server has no terminal, so no process proof exists.
fn interrupt_method(cli: &str) -> Option<&'static str> {
    match cli {
        "claude" => Some(
            "Send Escape to interrupt the current turn, then Ctrl+C if Claude Code puts the prompt back in its input box",
        ),
        "codex" => Some("Send Escape to interrupt the current turn"),
        _ => None,
    }
}

/// How long a sent Exit may wait for a verified exit before it is called unconfirmed.
pub const EXIT_WAIT_MS: u64 = 30_000;

/// Exact native versions are enabled only after the recorded live verification.
/// Unknown versions and remote transport cells never inherit local evidence.
pub fn capability(
    run: &Run,
    pane: Option<&Pane>,
    proof: Option<&VersionProof>,
    action: Action,
) -> Capability {
    capability_on_platform(run, pane, proof, action, std::env::consts::OS)
}

pub(crate) fn capability_on_platform(
    run: &Run,
    pane: Option<&Pane>,
    proof: Option<&VersionProof>,
    action: Action,
    os: &str,
) -> Capability {
    capability_seen(run, pane, proof, action, os, None, &[])
}

/// [`capability_on_platform`] that also knows why a run has no proof: the
/// version an unverified client reported (`seen`) and the processes sharing the
/// CLI's foreground terminal (`extras`). Both only word the reason; they never
/// enable anything.
pub(crate) fn capability_seen(
    run: &Run,
    pane: Option<&Pane>,
    proof: Option<&VersionProof>,
    action: Action,
    os: &str,
    seen: Option<&ClientInfo>,
    extras: &[String],
) -> Capability {
    if !measured_platform(os) {
        return Capability::disabled(
            "Native controls have not been live-verified on this operating system. Open the pane",
        );
    }
    if run.host != crate::state::LOCAL_HOST {
        return Capability::disabled(
            "Remote CLI control has not been live-verified over this spoke; open the pane",
        );
    }
    // Exit alone reaches an archived run: its process may still be live (Archive
    // unverified), and the same proofs below apply.
    if run.archived_ms.is_some() && !action.reaches_archived_run() {
        return Capability::disabled("Restore this archived run first");
    }
    if run.exited_ms.is_some() {
        return Capability::disabled("Agent exited; resume explicitly when supported");
    }
    if run.status != RunStatus::Running || run.agent_session.as_deref().is_none_or(str::is_empty) {
        return Capability::disabled("A running, pinned conversation is required");
    }
    if run.controls_unsettled() || !run.uncertain_input_ids().is_empty() {
        return Capability::disabled("Reconcile uncertain input before another control action");
    }
    let Some(pane) = pane else {
        return Capability::disabled("No freshly verified agent pane");
    };
    if run.adopted {
        return Capability::disabled("Running CLI version could not be verified for this adopted conversation. Open the pane");
    }
    let Some(proof) = proof else {
        if let Some(seen) = seen {
            return Capability::disabled(seen.unverified_reason(&run.cli, action));
        }
        // No terminal state enables Interrupt for a CLI it was not measured on.
        if !extras.is_empty() && (action == Action::Exit || interrupt_method(&run.cli).is_some()) {
            return Capability::disabled(extras_reason(&run.cli, action, extras));
        }
        if run.native_session.is_some() {
            let remedy = match (run.cli.as_str(), action) {
                ("codex", Action::Interrupt) => "press Escape to interrupt in Codex",
                ("claude", Action::Interrupt) => "press Escape to interrupt in Claude Code",
                (_, Action::Interrupt) => return Capability::disabled(INTERRUPT_UNMEASURED),
                ("claude", Action::Exit) => {
                    "run /mcp reconnect drover. If Exit stays disabled, use /exit in Claude Code"
                }
                ("codex", Action::Exit) => {
                    "use /exit in Codex, then Resume this run to start a new Drover bridge"
                }
                (_, Action::Exit) => "reconnect the drover MCP server",
            };
            return Capability::disabled(format!(
                "The current MCP connection could not be verified. Open the pane and {remedy}"
            ));
        }
        return Capability::disabled(
            "Running CLI version could not be verified for this conversation. Open the pane",
        );
    };
    let version = proof.identity.cli_version.as_str();
    if action == Action::Interrupt {
        let Some(method) =
            interrupt_method(&run.cli).filter(|_| trusted_proof_version(&run.cli, version))
        else {
            return Capability::disabled(INTERRUPT_UNMEASURED);
        };
        if pane.agent_status.as_deref() != Some("working") {
            return Capability::disabled("Interrupt requires the pinned conversation to be working; native approvals must be handled in the pane");
        }
        return Capability {
            enabled: true,
            method: Some(method.into()),
            reason:
                "Native Escape interruption live-verified while the test conversation was working"
                    .into(),
        };
    }
    if !matches!(pane.agent_status.as_deref(), Some("idle" | "done"))
        || run.awaiting_owner.is_some()
    {
        return Capability::disabled("Exit requires a verified idle agent with no native approval; interrupt first in the pane");
    }
    if !trusted_proof_version(&run.cli, version) {
        return Capability::disabled(format!(
            "Exit is not trusted for {} {}: only the verified major version is; open the pane",
            run.cli, version
        ));
    }
    Capability {
        enabled: true,
        method: Some("Send /exit through the CLI's own prompt".into()),
        reason: "Verified idle CLI exit; history, pending questions and ticket claims remain"
            .into(),
    }
}

/// What the daemon observed about the run's execution endpoint, for deciding
/// whether the owner may send a prompt.
pub struct PromptInputs<'a> {
    /// An owner prompt whose delivery is unknown and not yet dismissed.
    pub unresolved_prompt: bool,
    /// The local Herdr session is in a recorded outage.
    pub host_outage: bool,
    /// A remote run's host has no connected, pinned spoke.
    pub host_offline: bool,
    /// The run's recorded target matches the execution endpoint, or why not.
    pub endpoint: std::result::Result<(), String>,
    /// A fresh snapshot of the host's panes, or why there is none.
    pub panes: std::result::Result<&'a [Pane], String>,
    pub session: &'a str,
}

/// Whether the owner may add a prompt for this run now. Busy is not a reason to
/// refuse: a busy run queues the prompt. Every refusal says why, so the draft
/// stays on screen with its reason.
pub fn prompt_capability(run: &Run, input: &PromptInputs<'_>) -> Capability {
    if run.archived_ms.is_some() {
        return Capability::disabled("Restore this archived run first");
    }
    if run.exited_ms.is_some() {
        return Capability::disabled("Agent exited; resume it explicitly first");
    }
    if run.status != RunStatus::Running || run.agent_session.as_deref().is_none_or(str::is_empty) {
        return Capability::disabled("A running, pinned conversation is required");
    }
    if input.unresolved_prompt
        || run.controls_unsettled()
        || !run.unacknowledged_input_ids().is_empty()
    {
        return Capability::disabled(
            "Earlier input may have reached the pane. Inspect it and resolve the uncertain input first",
        );
    }
    if input.host_offline {
        return Capability::disabled(
            "Host offline: the remote host's spoke is disconnected. Queued prompts wait for it to reconnect",
        );
    }
    if input.host_outage {
        return Capability::disabled("Host outage: the Herdr session is unavailable");
    }
    if let Err(reason) = &input.endpoint {
        return Capability::disabled(format!("Target unverified: {reason}"));
    }
    let panes = match &input.panes {
        Ok(panes) => *panes,
        Err(reason) => return Capability::disabled(format!("Host outage: {reason}")),
    };
    let verification = crate::verify::verify(run, panes, input.session);
    if verification.state != crate::verify::VerificationState::Verified {
        return Capability::disabled(format!("Target unverified: {}", verification.reason));
    }
    let blocked = panes.iter().any(|p| {
        Some(&p.pane_id) == run.pane_id.as_ref() && p.agent_status.as_deref() == Some("blocked")
    });
    if blocked || run.pending_native_approval() || run.awaiting_owner.is_some() {
        return Capability::disabled("Waiting on a native approval, trust or control prompt");
    }
    Capability {
        enabled: true,
        method: Some("Queue this prompt; it is sent once the run is verified idle".into()),
        reason: String::new(),
    }
}

/// Cached source state can clear the reminder only after a trustworthy read.
/// An unavailable source keeps the exited dispatch visible for reconciliation.
pub fn claim_needs_attention(data: &crate::state::StateData, run: &Run) -> bool {
    // A cleared conversation's replacement has the ticket source but no claim.
    if run.exited_ms.is_none() || run.source_request_id.is_none() {
        return false;
    }
    let Some(crate::planning::SourcePreview {
        source: crate::planning::RunSource::Map { map_id, ticket, .. },
        ..
    }) = &run.source_preview
    else {
        return false;
    };
    let Some(map) = data.planning.maps.iter().find(|m| m.id == *map_id) else {
        return true;
    };
    if map.unavailable.is_some() {
        return true;
    }
    let Some(snapshot) = &map.snapshot else {
        return true;
    };
    if snapshot.read_ms < run.created_ms {
        return true;
    }
    snapshot
        .tickets
        .iter()
        .find(|t| t.number == *ticket)
        .is_none_or(|t| {
            t.status == "claimed" && (t.claim.is_none() || t.claim == run.source_request_id)
        })
}

impl Store {
    pub fn begin_control(&mut self, run_id: &str, attempt: Attempt) -> Result<Attempt> {
        ensure!(
            !attempt.request_id.is_empty()
                && attempt.request_id.len() <= 200
                && attempt
                    .request_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)),
            "invalid control request ID"
        );
        if let Some((run, existing)) = self.data.runs.iter().find_map(|r| {
            r.control_actions
                .iter()
                .find(|a| a.request_id == attempt.request_id)
                .map(|a| (r, a))
        }) {
            ensure!(
                run.id == run_id
                    && existing.action == attempt.action
                    && existing.identity == attempt.identity
                    && existing.method == attempt.method,
                "control request ID is bound to a different payload"
            );
            return Ok(existing.clone());
        }
        let index = self
            .data
            .runs
            .iter()
            .position(|r| r.id == run_id)
            .context("unknown run")?;
        let run = &self.data.runs[index];
        self.data.ensure_active_workstream(&run.workstream_id)?;
        ensure!(
            (attempt.action.reaches_archived_run() || run.archived_ms.is_none())
                && run.exited_ms.is_none(),
            "archived or exited run cannot receive input"
        );
        ensure!(
            !run.controls_unsettled(),
            "reconcile the prior action first"
        );
        ensure!(
            Identity::of(run, attempt.identity.cli_version.clone())
                .with_process(attempt.identity.process.clone())
                == attempt.identity,
            "run identity changed"
        );
        let previous = self.data.clone();
        self.data.runs[index].control_actions.push(attempt.clone());
        if let Err(e) = self.save() {
            self.data = previous;
            return Err(e);
        }
        Ok(attempt)
    }
    pub fn confirm_control_running(
        &mut self,
        run_id: &str,
        request_id: &str,
        expected: &Identity,
    ) -> Result<()> {
        let previous = self.data.clone();
        let run = self
            .data
            .runs
            .iter_mut()
            .find(|r| r.id == run_id)
            .context("unknown run")?;
        ensure!(
            Identity::of(run, expected.cli_version.clone()).with_process(expected.process.clone())
                == *expected,
            "Run identity changed"
        );
        let attempt = run
            .control_actions
            .iter_mut()
            .find(|a| a.request_id == request_id)
            .context("unknown control request")?;
        ensure!(
            attempt.identity == *expected
                && attempt.outcome.unsettled()
                && attempt.observed_absent_ms.is_none(),
            "Control outcome changed; refresh first"
        );
        attempt.owner_confirmed_running_ms = Some(crate::state::now_ms());
        attempt.detail = "Owner inspected and confirmed the same conversation still running. Original delivery remains unconfirmed; this request will never be resent".into();
        if let Err(e) = self.save() {
            self.data = previous;
            return Err(e);
        }
        Ok(())
    }
    pub fn dismiss_exited_approval(&mut self, id: &str, expected_exited_ms: u64) -> Result<()> {
        let previous = self.data.clone();
        let run = self
            .data
            .runs
            .iter_mut()
            .find(|r| r.id == id)
            .context("unknown run")?;
        ensure!(
            run.exited_ms == Some(expected_exited_ms) && run.pending_exited_approval(),
            "Exited native request changed; refresh first"
        );
        run.exited_approval_dismissed_ms = Some(crate::state::now_ms());
        if let Err(error) = self.save() {
            self.data = previous;
            return Err(error);
        }
        Ok(())
    }
    pub fn verify_input_box(&mut self, run_id: &str, request_id: &str) -> Result<()> {
        let previous = self.data.clone();
        self.data
            .runs
            .iter_mut()
            .find(|r| r.id == run_id)
            .context("unknown run")?
            .control_actions
            .iter_mut()
            .find(|a| a.request_id == request_id)
            .context("unknown control request")?
            .input_box_unverified = false;
        if let Err(e) = self.save() {
            self.data = previous;
            return Err(e);
        }
        Ok(())
    }
    pub fn settle_control(
        &mut self,
        run_id: &str,
        request_id: &str,
        outcome: Outcome,
        detail: &str,
    ) -> Result<()> {
        let previous = self.data.clone();
        let run = self
            .data
            .runs
            .iter_mut()
            .find(|r| r.id == run_id)
            .context("unknown run")?;
        let attempt = run
            .control_actions
            .iter_mut()
            .find(|a| a.request_id == request_id)
            .context("unknown control request")?;
        // A late transport reply cannot erase a newer, durable absence
        // observation or turn unconfirmed interrupt delivery into success.
        if attempt.observed_absent_ms.is_some() {
            return Ok(());
        }
        if !matches!(attempt.outcome, Outcome::Confirmed | Outcome::NotSent) {
            attempt.outcome = outcome;
            attempt.detail = detail.into();
            if outcome == Outcome::Confirmed && attempt.action == Action::Exit {
                run.exited_ms = Some(crate::state::now_ms());
            }
        }
        if let Err(e) = self.save() {
            self.data = previous;
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn attempt(run: &Run, id: &str) -> Attempt {
        Attempt {
            request_id: id.into(),
            action: Action::Exit,
            identity: Identity::of(run, "codex-cli 0.173.0".into()),
            method: "Send /exit through the CLI's own prompt".into(),
            outcome: Outcome::Sending,
            at_ms: 1,
            detail: "Intent".into(),
            owner_confirmed_running_ms: None,
            observed_absent_ms: None,
            input_box_unverified: false,
        }
    }
    #[test]
    fn input_intent_is_atomic_immutable_and_restart_cannot_resend() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = Store::open(&path).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "codex", "/tmp", "demo").unwrap();
        let value = attempt(&run, "same-request");
        let before = store.data.clone();
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(store.begin_control(&run.id, value.clone()).is_err());
        assert_eq!(store.data, before);
        std::fs::remove_dir(path.with_extension("json.tmp")).unwrap();
        store.begin_control(&run.id, value.clone()).unwrap();
        assert_eq!(store.begin_control(&run.id, value.clone()).unwrap(), value);
        let mut different = value;
        different.action = Action::Interrupt;
        assert!(store.begin_control(&run.id, different).is_err());
        drop(store);
        let mut store = Store::open(&path).unwrap();
        let saved = &store.data.runs[0].control_actions[0];
        assert_eq!(saved.request_id, "same-request");
        assert_eq!(saved.outcome, Outcome::Uncertain);
        let request = attempt(&store.data.runs[0], "new-request");
        assert!(store.begin_control(&run.id, request).is_err());
        let identity = store.data.runs[0].control_actions[0].identity.clone();
        store
            .confirm_control_running(&run.id, "same-request", &identity)
            .unwrap();
        assert_eq!(
            store.data.runs[0].control_actions[0].outcome,
            Outcome::Uncertain
        );
        assert!(!store.data.runs[0].control_actions[0].unsettled());
    }
    #[test]
    fn interrupt_absence_after_restart_reconciles_cleanup_without_claiming_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = Store::open(&path).unwrap();
        let project = store.create_project("P").unwrap();
        let workstream = store.create_workstream(&project.id, "W").unwrap();
        let run = store
            .create_run(&workstream.id, "codex", "/tmp", "demo")
            .unwrap();
        let run = store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("original".into());
                r.agent_session = Some("native".into());
            })
            .unwrap();
        let mut input = attempt(&run, "interrupt-unknown");
        input.action = Action::Interrupt;
        input.method = "Send Escape to interrupt the current turn".into();
        store.begin_control(&run.id, input.clone()).unwrap();
        drop(store);
        let mut store = Store::open(&path).unwrap();
        assert_eq!(
            store.data.runs[0].control_actions[0].outcome,
            Outcome::Uncertain
        );
        // Legacy attempts have no absence evidence and remain unresolved.
        let mut legacy = serde_json::to_value(&input).unwrap();
        legacy.as_object_mut().unwrap().remove("observed_absent_ms");
        assert!(serde_json::from_value::<Attempt>(legacy)
            .unwrap()
            .unsettled());
        let shell: Pane = serde_json::from_value(
            serde_json::json!({"pane_id":"w1:p1","terminal_id":"replacement","focused":false}),
        )
        .unwrap();
        let mut current = store.data.runs[0].clone();
        Observation::of(&current, std::slice::from_ref(&shell), "demo").reconcile(&mut current);
        assert!(
            current.controls_unsettled(),
            "Reused terminal cannot close uncertainty"
        );
        Observation::of(&current, &[], "other").reconcile(&mut current);
        assert!(
            current.controls_unsettled(),
            "Wrong target cannot close uncertainty"
        );
        let mut shell = shell;
        shell.terminal_id = Some("original".into());
        Observation::of(&current, &[shell], "demo").reconcile(&mut current);
        store.update_run(&run.id, |r| *r = current).unwrap();
        let observed = store.data.runs[0].control_actions[0].clone();
        assert!(store.data.runs[0].exited_ms.is_some());
        assert!(observed.observed_absent_ms.is_some());
        assert_eq!(observed.outcome, Outcome::Uncertain);
        assert!(!observed.unsettled());
        assert!(observed.detail.contains("delivery remains unconfirmed"));
        store
            .settle_control(&run.id, &input.request_id, Outcome::Confirmed, "Late reply")
            .unwrap();
        assert_eq!(
            store.data.runs[0].control_actions[0], observed,
            "Late reply preserves absence evidence and uncertainty"
        );
        assert_eq!(
            store.begin_control(&run.id, input).unwrap(),
            observed,
            "Duplicate retrieves; never resends"
        );
        assert!(store
            .begin_control(&run.id, attempt(&run, "another-request"))
            .is_err());
        drop(store);
        let mut store = Store::open(&path).unwrap();
        assert!(
            !store.data.runs[0].controls_unsettled(),
            "Reconciliation survives another restart"
        );
        store.set_run_archived(&run.id, true, None).unwrap();
        let target = crate::deletion::Target::Run(run.id.clone());
        let preview = store.data.deletion_preview(&target).unwrap();
        let checked = store.data.deletion_runs(&target).unwrap();
        store
            .delete_records(&preview, &preview.confirmation, &checked)
            .unwrap();
        assert!(
            store.data.runs.is_empty(),
            "Verified absence no longer permanently blocks cleanup"
        );
    }

    fn policy_proof(run: &Run, version: &str) -> VersionProof {
        VersionProof {
            run_id: run.id.clone(),
            identity: Identity::of(run, version.into()).with_process(Some(
                crate::process_identity::ProcessIdentity {
                    pid: 42,
                    parent: 1,
                    started: [1, 2],
                    group: 42,
                    terminal: 123,
                    executable: "/synthetic/codex".into(),
                    uid: 501,
                    image: crate::process_identity::ImageIdentity {
                        device: 1,
                        inode: 2,
                        address: 3,
                        modified: [4, 5],
                        changed: [6, 7],
                        size: 8,
                    },
                },
            )),
            client: ClientInfo {
                name: "codex-mcp-client".into(),
                version: "0.173.0".into(),
            },
            bridge_executable: "/synthetic/drover".into(),
        }
    }
    /// The bridge check, the version proof and the Exit capability read one
    /// table: every row enables Exit, and the version beside it does not.
    #[test]
    fn one_table_drives_the_bridge_check_the_proof_and_the_exit_reason() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        for v in VERIFIED_CLIENTS {
            let client = ClientInfo {
                name: v.client_name.into(),
                version: v.measured_client_version.into(),
            };
            assert_eq!(
                client.verified_version(v.cli).as_deref(),
                Some(v.measured_cli_version)
            );
            let mut run = store.create_run(&w.id, v.cli, "/tmp", "demo").unwrap();
            run.status = RunStatus::Running;
            run.agent_session = Some("native".into());
            let pane = Pane {
                pane_id: "p".into(),
                workspace_id: None,
                tab_id: None,
                terminal_id: Some("t".into()),
                focused: false,
                agent_status: Some("idle".into()),
                agent: Some(v.cli.into()),
                agent_session: Some("native".into()),
                cwd: None,
                state_change_seq: None,
                completion_seq: None,
            };
            let proof = policy_proof(&run, v.measured_cli_version);
            assert!(
                capability_on_platform(&run, Some(&pane), Some(&proof), Action::Exit, "macos")
                    .enabled,
                "{} is in the table, so Exit is on",
                v.measured_cli_version
            );
            let reason = ClientInfo {
                name: v.client_name.into(),
                version: "9.9.9".into(),
            }
            .unverified_reason(v.cli, Action::Exit);
            assert!(
                !ClientInfo {
                    name: v.client_name.into(),
                    version: "9.9.9".into()
                }
                .unverified_reason(v.cli, Action::Interrupt)
                .contains("Exit"),
                "the Interrupt row never says Exit"
            );
            assert!(
                reason.contains("9.9.9"),
                "names the installed version: {reason}"
            );
            assert!(
                reason.contains(&format!("{}.x", v.major)),
                "names the trusted major: {reason}"
            );
            assert!(
                reason.contains("Open the pane") && reason.contains("Archive"),
                "{reason}"
            );
        }
    }

    /// A client's own text is never echoed: it is bounded and plain before it
    /// is stored or worded into a reason.
    #[test]
    fn a_clients_version_text_is_sanitised_before_it_is_stored_or_shown() {
        let hostile = [
            "9.9.9\u{1b}[31mRED\u{1b}[0m".to_string(),
            "1.0\u{7}\n\r\0".to_string(),
            "<script>alert(1)</script>".to_string(),
            "9".repeat(10 * 1024),
            "é2.0".to_string(),
            String::new(),
            "   ".to_string(),
            "\t".to_string(),
        ];
        for text in hostile {
            let client = ClientInfo {
                name: "claude-code".into(),
                version: text.clone(),
            };
            let kept = client.sanitized();
            assert_eq!(
                kept.version,
                UNRECOGNISED,
                "{:?}",
                &text[..text.len().min(20)]
            );
            let reason = client.unverified_reason("claude", Action::Exit);
            assert!(
                reason.len() < 400,
                "the reason is bounded: {}",
                reason.len()
            );
            assert!(
                reason.chars().all(|c| !c.is_control()),
                "no control characters survive: {reason:?}"
            );
            assert!(reason.contains("Claude Code reported an unrecognised version"));
        }
        let ok = ClientInfo {
            name: "claude-code".into(),
            version: "2.1.351-beta.1+x_y z".into(),
        };
        assert_eq!(ok.sanitized(), ok, "plain versions are kept as reported");
        let limit = ClientInfo {
            name: "n".into(),
            version: "1".repeat(33),
        };
        assert_eq!(
            limit.sanitized().version,
            UNRECOGNISED,
            "33 characters is too long"
        );
    }

    /// A reported version only words the reason: Exit stays off and no
    /// verified-table row is added for it.
    #[test]
    fn an_unverified_version_words_the_reason_and_enables_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        let mut run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        run.status = RunStatus::Running;
        run.agent_session = Some("native".into());
        let pane = Pane {
            pane_id: "p".into(),
            workspace_id: None,
            tab_id: None,
            terminal_id: Some("t".into()),
            focused: false,
            agent_status: Some("idle".into()),
            agent: Some("claude".into()),
            agent_session: Some("native".into()),
            cwd: None,
            state_change_seq: None,
            completion_seq: None,
        };
        let seen = ClientInfo {
            name: "claude-code".into(),
            version: "3.0.1".into(),
        };
        for action in [Action::Exit, Action::Interrupt] {
            let cap = capability_seen(&run, Some(&pane), None, action, "macos", Some(&seen), &[]);
            assert!(!cap.enabled && cap.method.is_none());
            assert!(cap.reason.contains("3.0.1") && cap.reason.contains("2.x"));
            assert_eq!(cap.reason.contains("Exit is off"), action == Action::Exit);
        }
        let extras = ["caffeinate".to_string(), "no;de".into()];
        let held = capability_seen(
            &run,
            Some(&pane),
            None,
            Action::Exit,
            "macos",
            None,
            &extras,
        );
        assert!(!held.enabled && held.method.is_none());
        assert!(held.reason.contains("caffeinate, an unrecognised program"));
        assert!(!held.reason.contains("reconnect"));
        let no_seen = capability_seen(&run, Some(&pane), None, Action::Exit, "macos", None, &[]);
        assert!(no_seen.reason.contains("could not be verified"));

        // A previous witness can explain a lost connection without granting
        // anything after the hub's in-memory proof disappears.
        run.native_session = Some(crate::continuation::NativeSession {
            identity: policy_proof(&run, "2.1.336 (Claude Code)").identity,
        });
        for (cli, action, instruction) in [
            ("claude", Action::Exit, "/mcp reconnect drover"),
            ("claude", Action::Interrupt, "Escape"),
            ("opencode", Action::Interrupt, "Claude Code and Codex only"),
            ("codex", Action::Exit, "/exit"),
            ("codex", Action::Interrupt, "Escape"),
        ] {
            run.cli = cli.into();
            let cap = capability_seen(&run, Some(&pane), None, action, "macos", None, &[]);
            assert!(!cap.enabled && cap.method.is_none());
            assert!(cap.reason.contains(instruction), "{}", cap.reason);
        }
    }

    fn client(cli_name: &str, version: &str) -> ClientInfo {
        ClientInfo {
            name: cli_name.into(),
            version: version.into(),
        }
    }

    /// Lifting the version allow-list leaves the consistency check alone: a
    /// process proof taken at one version never matches another version's.
    #[test]
    fn the_identity_still_changes_with_the_exact_version_seen() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        let before = Identity::of(&run, "2.1.351 (Claude Code)".into());
        assert_eq!(before, Identity::of(&run, "2.1.351 (Claude Code)".into()));
        assert_ne!(before, Identity::of(&run, "2.1.352 (Claude Code)".into()));
        assert_ne!(before, Identity::of(&run, "2.9.0 (Claude Code)".into()));
    }

    /// The owner trusts the major version (ADR 0011): the measured versions, a
    /// newer minor, a newer patch with a build suffix pass; another major, a
    /// malformed or junk-suffixed version and a different client name do not.
    /// The proof records the version as reported, tail included.
    #[test]
    fn a_client_is_trusted_by_its_major_version_alone() {
        for (cli, name, ok, proof) in [
            ("claude", "claude-code", "2.1.336", "2.1.336 (Claude Code)"),
            ("claude", "claude-code", "2.1.351", "2.1.351 (Claude Code)"),
            ("claude", "claude-code", "2.9.0", "2.9.0 (Claude Code)"),
            ("claude", "claude-code", "2.1", "2.1 (Claude Code)"),
            (
                "claude",
                "claude-code",
                "2.1.352-beta.1+build_7",
                "2.1.352-beta.1+build_7 (Claude Code)",
            ),
            ("codex", "codex-mcp-client", "0.173.0", "codex-cli 0.173.0"),
            ("codex", "codex-mcp-client", "0.177.4", "codex-cli 0.177.4"),
            ("codex", "codex-mcp-client", "0.200.0", "codex-cli 0.200.0"),
            ("opencode", "opencode", "2.4.2", "opencode v2.4.2"),
            ("opencode", "opencode", "2.5.0", "opencode v2.5.0"),
        ] {
            assert_eq!(
                client(name, ok).verified_version(cli).as_deref(),
                Some(proof),
                "{cli} {ok}"
            );
            assert!(trusted_proof_version(cli, proof), "{proof}");
        }
        // The reported tail is part of the identity.
        assert_ne!(
            client("claude-code", "2.1.352-beta.1").verified_version("claude"),
            client("claude-code", "2.1.352").verified_version("claude")
        );
        for (cli, name, bad) in [
            ("claude", "claude-code", "3.0.0"),
            ("claude", "claude-code", "1.9.9"),
            ("codex", "codex-mcp-client", "1.0.0"),
            ("opencode", "opencode", "3.1.0"),
            ("claude", "claude-code", ""),
            ("claude", "claude-code", "two.one"),
            ("claude", "claude-code", "2"),
            ("claude", "claude-code", "v2.1.0"),
            ("claude", "claude-code", ".2.1"),
            ("claude", "claude-code", "2..1"),
            ("claude", "claude-code", "2.1."),
            ("claude", "claude-code", "02.1"),
            ("claude", "claude-code", "2.01"),
            ("claude", "claude-code", "99999999999999999999.1"),
            ("claude", "claude-code", "2.1.351 (Claude Code) injected"),
            ("claude", "claude-code", "2.1.351abc"),
            ("claude", "claude-code", "2.1.x"),
            ("claude", "claude-code", "2.1.351 x"),
            ("claude", "claude-code", "2.1.351 "),
            ("claude", "claude-code", "2.1.351\n"),
            ("claude", "claude-code", "2.1.351\0"),
            ("claude", "claude-code", "2.1.351-"),
            ("claude", "claude-code", "2.1.351-beta 1"),
            ("claude", "claude-code", "2.1.351-beta/../x"),
            (
                "claude",
                "claude-code",
                "2.1.351-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            ),
            ("claude", "other-client", "2.1.351"),
        ] {
            assert_eq!(
                client(name, bad).verified_version(cli),
                None,
                "{cli} {bad:?}"
            );
        }
        assert!(!trusted_proof_version("claude", "3.0.0 (Claude Code)"));
        assert!(!trusted_proof_version("claude", "2.1.351"));
        assert!(!trusted_proof_version(
            "claude",
            "2.1.351 (Claude Code) extra"
        ));
        assert!(!trusted_proof_version("claude", "2.1.351abc (Claude Code)"));
        assert!(!trusted_proof_version("claude", "02.1 (Claude Code)"));
        assert!(!trusted_proof_version("claude", "codex-cli 0.173.0"));
        assert!(!trusted_proof_version("claude", "garbage (Claude Code)"));
        // The Claude build directory: any strict version of any major names the
        // CLI (identification only); trust is decided from the reported version.
        assert!(is_claude_build_name("2.1.351") && is_claude_build_name("3.0.0"));
        assert!(!is_claude_build_name("claude") && !is_claude_build_name("2.1.351abc"));
        assert!(!is_claude_build_name("02.1") && !is_claude_build_name("2.1."));
    }

    /// A trusted version under another client name is a name problem and says so;
    /// an untrusted version says which major is trusted.
    #[test]
    fn a_wrong_client_name_is_not_explained_as_a_version_problem() {
        let renamed = client("other-client", "2.1.351").unverified_reason("claude", Action::Exit);
        assert!(renamed.contains("client name other-client"), "{renamed}");
        assert!(renamed.contains("claude-code"), "{renamed}");
        assert!(!renamed.contains("trusts"), "{renamed}");
        let unknown =
            client("x".repeat(40).as_str(), "2.1.351").unverified_reason("claude", Action::Exit);
        assert!(unknown.contains("unrecognised"), "{unknown}");
        let version = client("claude-code", "3.0.1").unverified_reason("claude", Action::Exit);
        assert!(
            version.contains("version 3.0.1") && version.contains("trusts Claude Code 2.x"),
            "{version}"
        );
        assert!(!version.contains("client name"), "{version}");
    }

    /// A newer minor of the trusted major turns Exit on and measured Interrupts on;
    /// the proof records the version actually reported.
    #[test]
    fn a_newer_minor_of_the_trusted_major_enables_exit_and_measured_interrupts() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        for (cli, proof) in [
            ("claude", "2.1.351 (Claude Code)"),
            ("codex", "codex-cli 0.177.4"),
            ("opencode", "opencode v2.9.1"),
        ] {
            let mut run = store.create_run(&w.id, cli, "/tmp", "demo").unwrap();
            run.status = RunStatus::Running;
            run.agent_session = Some("native".into());
            let mut pane = Pane {
                pane_id: "p".into(),
                workspace_id: None,
                tab_id: None,
                terminal_id: Some("t".into()),
                focused: false,
                agent_status: Some("idle".into()),
                agent: Some(cli.into()),
                agent_session: Some("native".into()),
                cwd: None,
                state_change_seq: None,
                completion_seq: None,
            };
            let witness = policy_proof(&run, proof);
            let exit =
                capability_on_platform(&run, Some(&pane), Some(&witness), Action::Exit, "macos");
            assert!(exit.enabled, "{proof}: {}", exit.reason);
            pane.agent_status = Some("working".into());
            let interrupt = capability_on_platform(
                &run,
                Some(&pane),
                Some(&witness),
                Action::Interrupt,
                "macos",
            );
            assert_eq!(
                interrupt.enabled,
                cli != "opencode",
                "{proof}: {}",
                interrupt.reason
            );
            // A different major is still off.
            pane.agent_status = Some("idle".into());
            let other = policy_proof(&run, &proof.replacen(['0', '2'], "7", 1));
            let refused =
                capability_on_platform(&run, Some(&pane), Some(&other), Action::Exit, "macos");
            assert!(!refused.enabled, "{}", other.identity.cli_version);
        }
    }

    #[test]
    fn unmeasured_operating_systems_cannot_admit_native_control_proof() {
        assert!(measured_platform("macos"));
        for os in ["linux", "windows", "freebsd", "unknown"] {
            assert!(!measured_platform(os), "No method evidence exists for {os}");
        }
        // On Linux CI exercise the production entry point as well: even known
        // native metadata cannot bypass the compiled host-platform refusal.
        if !cfg!(target_os = "macos") {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path().join("state.json")).unwrap();
            let project = store.create_project("P").unwrap();
            let workstream = store.create_workstream(&project.id, "W").unwrap();
            let run = store
                .create_run(&workstream.id, "codex", "/tmp", "demo")
                .unwrap();
            let proof = policy_proof(&run, "codex-cli 0.173.0");
            let capability = capability(&run, None, Some(&proof), Action::Exit);
            assert!(!capability.enabled);
            assert!(capability.reason.contains("operating system"));
            let native = proof.identity.process.unwrap();
            let hello = ClientHello {
                run_id: run.id.clone(),
                client: proof.client,
                bridge: native.clone(),
                native,
                pane_id: "w1:p1".into(),
            };
            let error = VersionProof::bind(hello, &run, 42, 501, "/synthetic/drover").unwrap_err();
            assert!(error
                .to_string()
                .contains("not been live-verified on this operating system"));
        }
    }

    #[test]
    fn unverified_cells_approval_and_busy_exit_stay_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        let mut run = store.create_run(&w.id, "codex", "/tmp", "demo").unwrap();
        run.status = RunStatus::Running;
        run.agent_session = Some("native".into());
        let mut pane = Pane {
            pane_id: "p".into(),
            workspace_id: None,
            tab_id: None,
            terminal_id: Some("t".into()),
            focused: false,
            agent_status: Some("idle".into()),
            agent: Some("codex".into()),
            agent_session: Some("native".into()),
            cwd: None,
            state_change_seq: None,
            completion_seq: None,
        };
        assert!(
            !capability_on_platform(&run, Some(&pane), None, Action::Exit, "macos").enabled,
            "An installed PATH executable cannot replace actual native process evidence"
        );
        let proof = policy_proof(&run, "codex-cli 0.173.0");
        let unknown = policy_proof(&run, "codex-cli future");
        assert!(
            capability_on_platform(&run, Some(&pane), Some(&proof), Action::Exit, "macos").enabled
        );
        assert!(
            !capability_on_platform(&run, Some(&pane), Some(&unknown), Action::Exit, "macos")
                .enabled
        );
        pane.agent_status = Some("working".into());
        assert!(
            !capability_on_platform(&run, Some(&pane), Some(&proof), Action::Exit, "macos").enabled
        );
        assert!(
            capability_on_platform(&run, Some(&pane), Some(&proof), Action::Interrupt, "macos")
                .enabled
        );
        pane.agent_status = Some("blocked".into());
        assert!(
            !capability_on_platform(&run, Some(&pane), Some(&proof), Action::Interrupt, "macos")
                .enabled
        );
        run.host = "remote".into();
        assert!(
            !capability_on_platform(&run, Some(&pane), Some(&proof), Action::Exit, "macos").enabled
        );
    }
    #[test]
    fn exit_is_enabled_for_an_archived_run_with_the_same_proofs_but_interrupt_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        let mut run = store.create_run(&w.id, "codex", "/tmp", "demo").unwrap();
        run.status = RunStatus::Running;
        run.agent_session = Some("native".into());
        let pane = Pane {
            pane_id: "p".into(),
            workspace_id: None,
            tab_id: None,
            terminal_id: Some("t".into()),
            focused: false,
            agent_status: Some("idle".into()),
            agent: Some("codex".into()),
            agent_session: Some("native".into()),
            cwd: None,
            state_change_seq: None,
            completion_seq: None,
        };
        let proof = policy_proof(&run, "codex-cli 0.173.0");
        run.archived_ms = Some(5);
        assert!(
            capability_on_platform(&run, Some(&pane), Some(&proof), Action::Exit, "macos").enabled
        );
        assert!(
            !capability_on_platform(&run, Some(&pane), Some(&proof), Action::Exit, "linux").enabled
        );
        assert!(
            !capability_on_platform(&run, Some(&pane), None, Action::Exit, "macos").enabled,
            "the process proof is still required"
        );
        assert!(
            !capability_on_platform(&run, Some(&pane), Some(&proof), Action::Interrupt, "macos")
                .enabled
        );
        run.host = "remote".into();
        assert!(
            !capability_on_platform(&run, Some(&pane), Some(&proof), Action::Exit, "macos").enabled
        );
    }
    #[test]
    fn an_exit_without_a_verified_absence_after_thirty_seconds_is_unconfirmed() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        let mut run = store.create_run(&w.id, "codex", "/tmp", "demo").unwrap();
        let mut attempt = Attempt {
            request_id: "x".into(),
            action: Action::Exit,
            identity: Identity::of(&run, "v".into()),
            method: "/exit".into(),
            outcome: Outcome::Submitted,
            at_ms: 1_000,
            detail: String::new(),
            owner_confirmed_running_ms: None,
            observed_absent_ms: None,
            input_box_unverified: false,
        };
        run.control_actions.push(attempt.clone());
        assert!(!run.exit_unconfirmed(1_000 + EXIT_WAIT_MS));
        assert!(run.exit_unconfirmed(1_001 + EXIT_WAIT_MS));
        attempt.outcome = Outcome::Confirmed;
        run.control_actions = vec![attempt.clone()];
        assert!(
            !run.exit_unconfirmed(999_999),
            "a verified exit is confirmed"
        );
        attempt.outcome = Outcome::NotSent;
        run.control_actions = vec![attempt];
        assert!(!run.exit_unconfirmed(999_999), "nothing was sent");
    }
    #[test]
    fn exited_request_dismissal_is_bound_transactional_and_retains_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = Store::open(&path).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        let r = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        store
            .update_run(&r.id, |r| {
                r.status = RunStatus::Running;
                r.exited_ms = Some(42);
                r.observe_native_approval(Some(true));
            })
            .unwrap();
        assert!(store.dismiss_exited_approval(&r.id, 43).is_err());
        let before = store.data.clone();
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(store.dismiss_exited_approval(&r.id, 42).is_err());
        assert_eq!(store.data, before);
        std::fs::remove_dir(path.with_extension("json.tmp")).unwrap();
        store.dismiss_exited_approval(&r.id, 42).unwrap();
        drop(store);
        let mut store = Store::open(&path).unwrap();
        let run = &mut store.data.runs[0];
        assert!(run.native_approval_pending);
        assert!(run.exited_approval_dismissed_ms.is_some());
        assert!(!run.pending_native_approval());
        run.observe_native_approval(Some(false));
        run.observe_native_approval(Some(true));
        assert!(run.pending_native_approval());
        assert!(run.exited_approval_dismissed_ms.is_none());
    }
}
