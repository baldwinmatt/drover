//! Durable hub state, persisted as `state.json`.

use crate::herdr::Pane;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const MAX_NAME: usize = 200;
pub(crate) const MAX_TEXT: usize = 4000;
/// One of the `doing`, `next` and `blocked` parts of a status report.
pub(crate) const MAX_STATUS_PART: usize = 1000;
/// The longest task prompt, in characters.
pub(crate) const MAX_TASK_PROMPT: usize = 16000;
pub(crate) const MAX_CHOICES: usize = 10;
/// The longest choice, in characters.
pub(crate) const MAX_CHOICE_CHARS: usize = MAX_NAME;
pub(crate) const MAX_BATCH_QUESTIONS: usize = 20;
pub(crate) const MAX_REQUEST_ID_BYTES: usize = 120;

/// Owned diagnostic retired atomically when the first task intent is saved.
/// How a run's detail opens while its task is unsent. Recording the send replaces
/// such a detail.
pub(crate) const PROMPT_UNSENT: &str = "Workflow prompt was not sent:";
pub(crate) const FIRST_PROMPT_TIMEOUT: &str = "Workflow prompt was not sent: readiness deadline elapsed. Make the verified pane ready and restart the hub for guarded submission; do not enter the task manually.";

/// Owner-set rank, highest first. Older state defaults to `next`.
///
/// The variants are declared in rank order, so the derived `Ord` is the order
/// of buckets in a ranked list, highest first.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Now,
    #[default]
    Next,
    Later,
    Parked,
}

/// Which way a rank move goes: up is toward the front of the bucket.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Up,
    Down,
}

/// The nearest entry before (up) or after (down) `index` that `same_bucket` accepts.
fn neighbour_index<T>(
    items: &[T],
    index: usize,
    direction: Direction,
    same_bucket: impl Fn(&T) -> bool,
) -> Option<usize> {
    match direction {
        Direction::Up => (0..index).rev().find(|&i| same_bucket(&items[i])),
        Direction::Down => (index + 1..items.len()).find(|&i| same_bucket(&items[i])),
    }
}

/// What a Herdr workspace is bound to: identity, never display names.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceKey {
    pub project_id: String,
    pub workstream_id: String,
    pub host: String,
    pub target: crate::herdr::HerdrTarget,
}

/// A workspace Drover created for a [`WorkspaceKey`]. The token is written into
/// the workspace label and checked before every launch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceBinding {
    #[serde(flatten)]
    pub key: WorkspaceKey,
    pub workspace_id: String,
    pub token: String,
    pub created_ms: u64,
}

/// The journal entry written before `workspace create`. After an unknown
/// outcome it is how the workspace is found again, by its marker, not recreated.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceIntent {
    #[serde(flatten)]
    pub key: WorkspaceKey,
    pub request_id: String,
    pub token: String,
    pub started_ms: u64,
    /// The create reply was lost or malformed, so the workspace may exist.
    pub outcome_unknown: bool,
}

/// What a new project can be given besides its name and slug.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectSetup {
    #[serde(default)]
    pub priority: Priority,
    #[serde(default)]
    pub default_host: Option<String>,
    /// Checkout path per host ID.
    #[serde(default)]
    pub checkouts: std::collections::BTreeMap<String, String>,
}

fn validate_execution(
    default_host: Option<&str>,
    checkouts: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    if default_host.is_some_and(|h| h.trim().is_empty() || h.len() > 200)
        || checkouts.iter().any(|(host, path)| {
            host.trim().is_empty() || host.len() > 200 || !Path::new(path).is_absolute()
        })
    {
        bail!("provide a host name and absolute checkout paths");
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Project {
    #[serde(default)]
    pub archive: Option<crate::lifecycle::Archive>,
    #[serde(default)]
    pub default_host: Option<String>,
    #[serde(default)]
    pub checkouts: std::collections::BTreeMap<String, String>,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub created_ms: u64,
    #[serde(default)]
    pub priority: Priority,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Workstream {
    #[serde(default)]
    pub archive: Option<crate::lifecycle::Archive>,
    pub id: String,
    pub project_id: String,
    pub name: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub created_ms: u64,
    #[serde(default)]
    pub priority: Priority,
}

/// `launching` → `running` | `failed` | `unknown`. `failed` means Drover
/// confirmed nothing started; `unknown` means a launch may have succeeded.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Launching,
    Running,
    Failed,
    Unknown,
}

impl RunStatus {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Launching => "launching",
            Self::Running => "running",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

/// An owner-selected role. Prompt text and agent reports never select this value.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Review,
    Research,
    Implementation,
    Grilling,
    Design,
    #[default]
    None,
}
impl AgentKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Review => "Review",
            Self::Research => "Research",
            Self::Implementation => "Implementation",
            Self::Grilling => "Grilling",
            Self::Design => "Design",
            Self::None => "Agent",
        }
    }
}

/// Explicit agent attestation, separate from the legacy "finished" marker.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CompletionOutcome {
    Succeeded,
    Blocked,
    Failed,
    Unknown,
}

/// Where a map ticket stands in its review loop, as its run reported it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TicketGateKind {
    Review,
    Fix,
    Pass,
    PassWithMinors,
    Blocked,
}

/// A run's report of its ticket's gate: counts only, never free text.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TicketGate {
    pub gate: TicketGateKind,
    pub round: u32,
    pub issues_found: u32,
}

pub const TICKET_GATE_REFUSAL: &str =
    "ticket_gate needs a gate (review, fix, pass, pass_with_minors or blocked), a round of 1 to 99 and issues_found of 0 to 9999";
pub const TICKET_GATE_NOT_A_TICKET_RUN: &str =
    "ticket_gate is only for a run launched from a map ticket";

impl TicketGate {
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            (1..=99).contains(&self.round) && self.issues_found <= 9999,
            TICKET_GATE_REFUSAL
        );
        Ok(())
    }
}

/// The structured parts of a status report. Each report replaces all of them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatusParts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doing: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
    /// When the blocker was first reported. The hub sets it, and repeating the
    /// same blocker keeps it, so an acknowledged item does not come back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_since_ms: Option<u64>,
}

impl StatusParts {
    /// Trim the parts and drop those that say nothing, including a `next` or
    /// `blocked` of "no" or "none"; `None` when nothing is left.
    pub fn cleaned(parts: Option<Box<Self>>) -> Result<Option<Box<Self>>> {
        let Some(mut parts) = parts else {
            return Ok(None);
        };
        let clean = |part: Option<String>, name: &str| {
            part.filter(|p| !p.trim().is_empty())
                .map(|p| clean_text(&p, name, MAX_STATUS_PART))
                .transpose()
        };
        let said = |part: &String| {
            let word = part.strip_suffix('.').unwrap_or(part);
            !word.eq_ignore_ascii_case("no") && !word.eq_ignore_ascii_case("none")
        };
        parts.blocked_since_ms = None;
        parts.doing = clean(parts.doing, "doing")?;
        parts.next = clean(parts.next, "next")?.filter(said);
        parts.blocked = clean(parts.blocked, "blocked")?.filter(said);
        Ok((*parts != Self::default()).then_some(parts))
    }
}

/// What an unfinished run's latest report says it is blocked on. A finished,
/// exited or outcome-bearing report is not mid-run.
pub(crate) fn open_blocker(
    parts: Option<&StatusParts>,
    completed_ms: Option<u64>,
    completion_outcome: Option<CompletionOutcome>,
    exited_ms: Option<u64>,
) -> Option<&str> {
    if completed_ms.is_some() || completion_outcome.is_some() || exited_ms.is_some() {
        return None;
    }
    parts?.blocked.as_deref()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompletionIdentity {
    pub host: String,
    pub spoke_id: Option<String>,
    pub target: crate::herdr::HerdrTarget,
    pub herdr_session: String,
    pub cli: String,
    pub pane_id: String,
    pub terminal_id: String,
    pub conversation: String,
}
impl CompletionIdentity {
    pub fn of(run: &Run) -> Option<Self> {
        Some(Self {
            host: run.host.clone(),
            spoke_id: run.spoke_id.clone(),
            target: run.herdr_target.clone()?,
            herdr_session: run.herdr_session.clone(),
            cli: run.cli.clone(),
            pane_id: run.pane_id.clone()?,
            terminal_id: run.terminal_id.clone()?,
            conversation: run.agent_session.clone()?,
        })
    }
}

/// What the owner acknowledged when archiving a run: the fixed warning codes
/// (see [`crate::lifecycle::ArchiveWarning`]) and, when Drover could not verify
/// the run's process, the evidence it had. Names of sessions and the probe
/// result only, never pane contents or prompts. Kept across Restore.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArchiveOverrides {
    /// Every warning code the owner confirmed. Empty in records written before
    /// every override was recorded; read them through [`Self::all_codes`].
    #[serde(default)]
    pub codes: Vec<String>,
    /// `target_changed`, `session_unreachable` or `spoke_unreachable` when the
    /// process could not be verified; empty otherwise.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub recorded_session: String,
    #[serde(default)]
    pub current_target: String,
    #[serde(default)]
    pub probe: String,
    pub at_ms: u64,
}

impl ArchiveOverrides {
    /// The confirmed codes, including the one an older record implies by its kind.
    pub fn all_codes(&self) -> Vec<String> {
        if self.codes.is_empty() && !self.kind.is_empty() {
            return vec![self.kind.clone()];
        }
        self.codes.clone()
    }
}

/// What happened to the pane after a verified Exit. `Closing` is saved before
/// the destructive call, so a restart that finds it knows the result is unknown.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PaneClose {
    Closing,
    Closed,
    Failed,
}

/// The closing steps after a verified Exit: pane close, then archive. Written
/// once per run and never retried, so an uncertain close is never repeated.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExitClosure {
    pub pane: PaneClose,
    pub detail: String,
    pub at_ms: u64,
    /// Why the run was left exited but not archived, when archiving needed the owner to confirm warnings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_blocked: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Run {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_closure: Option<ExitClosure>,
    /// When an exited run was last reopened or resumed; an earlier Exit no longer closes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopened_ms: Option<u64>,
    #[serde(default)]
    pub native_session: Option<crate::continuation::NativeSession>,
    #[serde(default)]
    pub predecessor_run_id: Option<String>,
    #[serde(default)]
    pub continuations: Vec<crate::continuation::Attempt>,
    #[serde(default)]
    pub completion_outcome: Option<CompletionOutcome>,
    #[serde(default)]
    pub completion_identity: Option<CompletionIdentity>,
    /// The last gate this map-ticket run reported for its ticket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_gate: Option<TicketGate>,
    #[serde(default)]
    pub auto_close: crate::auto_close::State,
    #[serde(default)]
    pub native_approval_pending: bool,
    #[serde(default)]
    pub exited_approval_dismissed_ms: Option<u64>,
    #[serde(default)]
    pub archive_cascade: Option<String>,
    /// The run that adopted this run's pane when its conversation was cleared.
    /// Set together with the archive; Restore leaves it as history and a
    /// confirmed Resume clears it.
    #[serde(default)]
    pub replaced_by: Option<String>,
    /// The run this one replaced: the previous conversation in the same pane.
    #[serde(default)]
    pub replaces: Option<String>,
    #[serde(default)]
    pub control_actions: Vec<crate::run_controls::Attempt>,
    #[serde(default)]
    pub exited_ms: Option<u64>,
    #[serde(default)]
    pub archived_ms: Option<u64>,
    #[serde(default)]
    pub completed_ms: Option<u64>,
    /// Recorded by code paths that stopped before requesting a Herdr launch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_herdr_launch_attempt: bool,
    /// Herdr refused the start command's line before queuing any input, so the
    /// agent never started. Set only with the Failed status.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub start_refused_before_input: bool,
    /// The owner explicitly gave up on releasing this failed run's ticket
    /// claim because the release can never succeed (replaced spoke, removed
    /// host, missing checkout). The ticket stays claimed in its map.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claim_abandoned: bool,
    /// The label this run's launch tab was created with, recorded before the
    /// request so an unconfirmed create can be looked up by it later even after
    /// the run is renamed. `None` for a run launched before this was recorded
    /// (its label was `<cli> <run id>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_label: Option<String>,
    /// The same for the tab of the latest resume attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_tab_label: Option<String>,
    #[serde(default)]
    pub agent_kind: AgentKind,
    #[serde(default)]
    pub kind_number: u64,
    #[serde(default)]
    pub custom_name: Option<String>,
    #[serde(default)]
    pub herdr_target: Option<crate::herdr::HerdrTarget>,
    #[serde(default)]
    pub source_request_id: Option<String>,
    #[serde(default)]
    pub source_stage: Option<crate::planning::SourceStage>,
    #[serde(default)]
    pub source_preview: Option<crate::planning::SourcePreview>,
    #[serde(default)]
    pub workflow_request_id: Option<String>,
    #[serde(default)]
    pub launch_prompt_outcome: Option<InputOutcome>,
    /// Owner acknowledgements suppress reminders, never prove delivery or permit retry.
    #[serde(default)]
    pub delivery_acknowledgements: std::collections::BTreeSet<String>,
    /// Age of the current native attention item, independent of run launch age.
    #[serde(default)]
    pub attention_since_ms: Option<u64>,
    #[serde(default)]
    pub launch: Option<crate::workflow::EffectiveLaunch>,
    /// Permanent Drover run ID.
    pub id: String,
    pub workstream_id: String,
    pub cli: String,
    pub cwd: String,
    pub status: RunStatus,
    /// Human-readable launch progress or failure detail.
    pub detail: String,
    pub herdr_session: String,
    /// Where the live instance was last seen. Locates, does not identify.
    pub pane_id: Option<String>,
    pub terminal_id: Option<String>,
    pub created_ms: u64,
    /// True when the owner adopted an already running pane.
    #[serde(default)]
    pub adopted: bool,
    /// Agent conversation seen when the run was adopted. A different session
    /// in the same pane is a different agent.
    #[serde(default)]
    pub agent_session: Option<String>,
    /// Latest status the agent reported through its run-scoped MCP tool.
    #[serde(default)]
    pub reported_status: Option<String>,
    #[serde(default)]
    pub reported_ms: Option<u64>,
    /// Structured parts of that report. Boxed to keep `Run` small on the stack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_parts: Option<Box<StatusParts>>,
    /// Set while the CLI waits on the owner for something only its own
    /// dialog can take, such as `trust_folder`. The run stays `launching`.
    #[serde(default)]
    pub awaiting_owner: Option<String>,
    /// Persist before sending native input; an uncertain action is never repeated.
    #[serde(default)]
    pub trust_decision: Option<TrustDecision>,
    #[serde(default = "local_host")]
    pub host: String,
    #[serde(default)]
    pub spoke_id: Option<String>,
}

/// The name a run is shown by, from the fields every run record carries.
pub(crate) fn run_display_name(
    custom_name: Option<&str>,
    kind: AgentKind,
    kind_number: u64,
) -> String {
    custom_name.map_or_else(|| format!("{} {kind_number}", kind.label()), str::to_owned)
}

/// Inputs whose delivery is unknown, by the ID the owner acknowledges them with.
pub(crate) fn uncertain_input_ids(
    launch_prompt_outcome: Option<InputOutcome>,
    trust_decision: Option<&TrustDecision>,
) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    if launch_prompt_outcome == Some(InputOutcome::DeliveryUnknown) {
        ids.insert("initial_task".into());
    }
    if let Some(decision) = trust_decision {
        if decision.outcome == InputOutcome::DeliveryUnknown {
            ids.insert(format!("trust:{}", decision.request_id));
        }
    }
    ids
}

impl Run {
    pub fn proven_never_started(&self) -> bool {
        use crate::planning::SourceStage::{Claimed, Preparing};
        self.status == RunStatus::Failed
            && (self.no_herdr_launch_attempt
                || self.start_refused_before_input
                || matches!(self.source_stage, Some(Preparing | Claimed)))
    }

    /// A Map run whose ticket claim is still held. Archive keeps the claim and
    /// never edits map Markdown.
    pub fn holds_ticket_claim(&self) -> bool {
        self.source_request_id.is_some()
            && !self.claim_abandoned
            && self.source_stage != Some(crate::planning::SourceStage::Released)
            && matches!(
                self.source_preview.as_ref().map(|p| &p.source),
                Some(crate::planning::RunSource::Map { .. })
            )
    }

    /// A failed Map run whose ticket claim has not been confirmed released.
    pub fn source_release_pending(&self) -> bool {
        self.status == RunStatus::Failed
            && !self.claim_abandoned
            && self.source_stage != Some(crate::planning::SourceStage::Released)
            && self.source_request_id.is_some()
            && matches!(
                self.source_preview.as_ref().map(|p| &p.source),
                Some(crate::planning::RunSource::Map { .. })
            )
    }

    /// A claim the background sweep may release: pending, and not archived
    /// (Archive never leads to a map edit; Restore lets the sweep act again).
    pub fn releasable_claim(&self) -> bool {
        self.archived_ms.is_none() && self.source_release_pending()
    }

    /// Whether the run was launched from a map ticket.
    pub fn is_map_ticket_run(&self) -> bool {
        matches!(
            self.source_preview.as_ref().map(|p| &p.source),
            Some(crate::planning::RunSource::Map { .. })
        )
    }

    pub fn completion_phase_started_ms(&self) -> u64 {
        self.continuations
            .iter()
            .filter(|a| a.preview.action == crate::continuation::Action::Resume)
            .filter_map(|a| a.confirmed_ms)
            .max()
            .unwrap_or(0)
    }
    pub fn successfully_completed(&self) -> bool {
        self.completed_ms.is_some()
            && self
                .reported_ms
                .is_some_and(|at| at >= self.completion_phase_started_ms())
            && self.completion_outcome == Some(CompletionOutcome::Succeeded)
            && self
                .completion_identity
                .as_ref()
                .is_some_and(|identity| CompletionIdentity::of(self).as_ref() == Some(identity))
    }
    /// An Exit was verified: the run is closed whether or not it ever reported
    /// completion. A conversation resumed since is open again.
    pub fn closed_by_exit(&self) -> bool {
        self.control_actions.iter().any(|a| {
            a.action == crate::run_controls::Action::Exit
                && a.outcome == crate::run_controls::Outcome::Confirmed
                && self.reopened_ms.is_none_or(|reopened| a.at_ms > reopened)
        })
    }
    /// The exited conversation is running again outside Drover; the last report stays.
    pub fn reopen_exited(&mut self) {
        self.exited_ms = None;
        self.begin_process(now_ms());
    }
    /// Forget a reported blocker that no longer describes what is running.
    fn drop_blocker(&mut self) {
        if let Some(parts) = &mut self.status_parts {
            parts.blocked = None;
            parts.blocked_since_ms = None;
        }
    }
    /// A new process carries the conversation from `at`: the exit, completion
    /// and auto-close state of the previous one no longer apply.
    pub(crate) fn begin_process(&mut self, at: u64) {
        self.drop_blocker();
        self.reopened_ms = Some(at);
        self.exit_closure = None;
        self.completed_ms = None;
        self.completion_outcome = None;
        self.completion_identity = None;
        self.auto_close.resumed(at);
    }
    /// A sent Exit has waited past the verification window without a verified exit.
    pub fn exit_unconfirmed(&self, now_ms: u64) -> bool {
        self.exited_ms.is_none()
            && self
                .control_actions
                .iter()
                .rev()
                .find(|a| a.action == crate::run_controls::Action::Exit)
                .is_some_and(|a| {
                    a.unsettled()
                        && now_ms.saturating_sub(a.at_ms) > crate::run_controls::EXIT_WAIT_MS
                })
    }
    /// The blocker of this run's latest report, while that report is mid-run.
    pub fn open_blocker(&self) -> Option<&str> {
        open_blocker(
            self.status_parts.as_deref(),
            self.completed_ms,
            self.completion_outcome,
            self.exited_ms,
        )
    }
    pub fn completion_needs_attention(&self) -> bool {
        match self.completion_outcome {
            Some(CompletionOutcome::Succeeded) => !self.successfully_completed(),
            Some(_) => true,
            None => false, // Legacy completion still works for manual lifecycle; never auto-close.
        }
    }
    fn record_completion(
        &mut self,
        message: String,
        completed: bool,
        outcome: Option<CompletionOutcome>,
        at: u64,
        verified_instance: bool,
        parts: Option<Box<StatusParts>>,
    ) {
        let previous = self.status_parts.take();
        self.status_parts = parts;
        if let Some(parts) = &mut self.status_parts {
            parts.blocked_since_ms = parts.blocked.as_ref().map(|blocked| {
                previous
                    .filter(|p| p.blocked.as_ref() == Some(blocked))
                    .and_then(|p| p.blocked_since_ms)
                    .unwrap_or(at)
            });
        }
        self.reported_status = Some(message);
        self.reported_ms = Some(at);
        self.completed_ms = completed.then_some(at);
        self.completion_outcome = if !completed && outcome == Some(CompletionOutcome::Succeeded) {
            None
        } else {
            outcome
        };
        self.completion_identity = if verified_instance && self.completion_outcome.is_some() {
            CompletionIdentity::of(self)
        } else {
            None
        };
    }
    pub fn observe_native_approval(&mut self, observed: Option<bool>) {
        if let Some(pending) = observed {
            if pending && !self.native_approval_pending {
                self.exited_approval_dismissed_ms = None;
            }
            self.native_approval_pending = pending;
        }
    }

    pub fn pending_native_approval(&self) -> bool {
        self.native_approval_pending && self.exited_approval_dismissed_ms.is_none()
    }
    pub fn pending_exited_approval(&self) -> bool {
        self.exited_ms.is_some() && self.pending_native_approval()
    }

    /// Not archived, exited or failed to start: its pane may still be working.
    pub(crate) fn unfinished(&self) -> bool {
        self.archived_ms.is_none() && self.exited_ms.is_none() && self.status != RunStatus::Failed
    }

    pub fn controls_unsettled(&self) -> bool {
        self.control_actions.iter().any(|a| a.unsettled())
    }
    pub fn uncertain_input_ids(&self) -> std::collections::BTreeSet<String> {
        uncertain_input_ids(self.launch_prompt_outcome, self.trust_decision.as_ref())
    }
    pub fn unacknowledged_input_ids(&self) -> std::collections::BTreeSet<String> {
        let mut ids = self.uncertain_input_ids();
        ids.retain(|id| !self.delivery_acknowledgements.contains(id));
        ids
    }
    pub fn display_name(&self) -> String {
        run_display_name(
            self.custom_name.as_deref(),
            self.agent_kind,
            self.kind_number,
        )
    }

    /// Missing observations cannot clear a pinned conversation. A different
    /// observed conversation cannot take over the durable run.
    pub(crate) fn pin_session(&mut self, observed: Option<String>) -> bool {
        match (&self.agent_session, observed) {
            (Some(expected), Some(observed)) => expected == &observed,
            (None, Some(observed)) => {
                self.agent_session = Some(observed);
                true
            }
            (_, None) => true,
        }
    }
}

/// Durable progress of one input attempt. Submission may be followed by an
/// observed result; a late acknowledgment must never erase that result.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputOutcome {
    Sending,
    Submitted,
    DeliveryUnknown,
    Confirmed,
    Conflicted,
}
impl InputOutcome {
    pub fn submitted(&mut self, success: bool) {
        if *self == Self::Sending {
            *self = if success {
                Self::Submitted
            } else {
                Self::DeliveryUnknown
            };
        }
    }
    pub fn observed(&mut self, agrees: bool) {
        if !matches!(self, Self::Confirmed | Self::Conflicted) {
            *self = if agrees {
                Self::Confirmed
            } else {
                Self::Conflicted
            };
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrustDecision {
    pub request_id: String,
    pub allow: bool,
    pub outcome: InputOutcome,
}

/// The id of the hub's own host.
pub const LOCAL_HOST: &str = "local";

fn local_host() -> String {
    LOCAL_HOST.to_string()
}

/// A managed remote host, reached through an SSH relay to its spoke.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostRecord {
    #[serde(default)]
    pub herdr_target: Option<crate::herdr::HerdrTarget>,
    pub id: String,
    /// The SSH destination the owner configured.
    pub target: String,
    /// The spoke ID first seen at `target`. Control stays off if another
    /// spoke answers, until the owner rebinds.
    #[serde(default)]
    pub spoke_id: Option<String>,
    #[serde(default)]
    pub link_status: Option<crate::host::LinkStatus>,
}

/// `waiting` → `answer_saved` → `delivered`. A saved answer stays available
/// by question ID until Drover confirms the agent received it. The owner can
/// dismiss a waiting or undelivered question. The asking run can withdraw a
/// waiting one; an answered question is never withdrawn.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QuestionStatus {
    Waiting,
    AnswerSaved,
    Delivered,
    Dismissed,
    Withdrawn,
}

/// Why a typed answer stays on the hub. It is about that answer, so the
/// run-wide wake notes leave it in place.
const HELD_FOR_OLD_SPOKE: &str =
    "The spoke on this host is too old for an answer outside the choices; upgrade and restart it";

/// What a run no longer needs answered.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WithdrawTarget {
    Question(String),
    Batch(String),
}

impl QuestionStatus {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Waiting | Self::AnswerSaved)
    }

    /// Closed by the owner or the asking run rather than by an answer.
    pub(crate) fn is_abandoned(self) -> bool {
        matches!(self, Self::Dismissed | Self::Withdrawn)
    }

    /// Whether the question still holds up archiving its records or closing its run.
    pub(crate) fn awaits_follow_up(self) -> bool {
        !matches!(self, Self::Delivered | Self::Withdrawn)
    }
}

/// A structured request for owner input from one agent run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Question {
    #[serde(default)]
    pub batch_id: Option<String>,
    #[serde(default)]
    pub recommendation: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub shared_note: Option<String>,
    pub id: String,
    pub run_id: String,
    pub text: String,
    #[serde(default)]
    pub choices: Vec<String>,
    pub status: QuestionStatus,
    #[serde(default)]
    pub answer: Option<String>,
    pub asked_ms: u64,
    #[serde(default)]
    pub answered_ms: Option<u64>,
    /// None means no wake has been attempted. Sending/unknown are not retried.
    #[serde(default)]
    pub wake_outcome: Option<InputOutcome>,
    /// Why the hub last held this answer's wake back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_wait: Option<String>,
}

impl Question {
    /// Take the hub's saved answer on an execution host.
    pub(crate) fn save_answer(
        &mut self,
        answer: String,
        note: Option<String>,
        shared_note: Option<String>,
    ) {
        self.answer = Some(answer);
        self.note = note;
        self.shared_note = shared_note;
        self.status = QuestionStatus::AnswerSaved;
        self.answered_ms = Some(now_ms());
    }

    /// The owner typed an answer instead of picking an offered choice.
    pub(crate) fn answered_in_own_words(&self) -> bool {
        !self.choices.is_empty()
            && self
                .answer
                .as_ref()
                .is_some_and(|answer| !self.choices.contains(answer))
    }
}

/// Immutable agent input; a recommendation is never an accepted owner answer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatchQuestionInput {
    pub text: String,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub recommendation: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatchAnswer {
    pub question_id: String,
    pub answer: String,
    #[serde(default)]
    pub note: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatchSubmission {
    pub request_id: String,
    pub version: u64,
    pub answers: Vec<BatchAnswer>,
    #[serde(default)]
    pub shared_note: Option<String>,
}
/// Owned entirely by run_id: deletion removes this record alongside its questions.
/// Receipts retain the original reviewed payload so a retry cannot change intent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuestionBatch {
    pub id: String,
    pub run_id: String,
    pub request_id: String,
    pub input: Vec<BatchQuestionInput>,
    pub question_ids: Vec<String>,
    pub version: u64,
    #[serde(default)]
    pub submissions: Vec<BatchSubmission>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuestionBatchView {
    pub batch: QuestionBatch,
    pub questions: Vec<Question>,
}
pub(crate) fn request_identity(value: &str) -> Result<()> {
    anyhow::ensure!(
        !value.is_empty()
            && value.len() <= MAX_REQUEST_ID_BYTES
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)),
        "invalid request identity"
    );
    Ok(())
}
fn batch_text(value: &str, what: &str, max: usize) -> Result<()> {
    clean_text(value, what, max)?;
    anyhow::ensure!(
        value.chars().count() <= max,
        "{what} must be at most {max} characters"
    );
    Ok(())
}
pub(crate) fn validate_batch_input(input: &[BatchQuestionInput]) -> Result<()> {
    anyhow::ensure!(
        !input.is_empty() && input.len() <= MAX_BATCH_QUESTIONS,
        "a batch needs 1 to {MAX_BATCH_QUESTIONS} questions"
    );
    for q in input {
        batch_text(&q.text, "question", MAX_TEXT)?;
        anyhow::ensure!(q.choices.len() <= MAX_CHOICES, "too many choices");
        for choice in &q.choices {
            batch_text(choice, "choice", MAX_CHOICE_CHARS)?;
            anyhow::ensure!(
                choice.trim() == choice,
                "choice must not have surrounding whitespace"
            );
        }
        let unique: std::collections::BTreeSet<_> = q.choices.iter().collect();
        anyhow::ensure!(unique.len() == q.choices.len(), "duplicate choices");
        if let Some(answer) = &q.recommendation {
            batch_text(answer, "recommendation", MAX_TEXT)?;
            anyhow::ensure!(
                q.choices.is_empty() || q.choices.contains(answer),
                "recommendation must be an offered choice"
            );
        }
    }
    Ok(())
}
pub(crate) fn new_question_batch(
    run_id: &str,
    request_id: &str,
    input: Vec<BatchQuestionInput>,
) -> Result<QuestionBatchView> {
    request_identity(request_id)?;
    validate_batch_input(&input)?;
    let id = format!("qb_{}", crate::random_hex(16));
    let questions: Vec<_> = input
        .iter()
        .map(|q| Question {
            id: format!("q_{}", crate::random_hex(16)),
            run_id: run_id.into(),
            batch_id: Some(id.clone()),
            recommendation: q.recommendation.clone(),
            text: q.text.clone(),
            choices: q.choices.clone(),
            status: QuestionStatus::Waiting,
            answer: None,
            note: None,
            shared_note: None,
            asked_ms: now_ms(),
            answered_ms: None,
            wake_outcome: None,
            wake_wait: None,
        })
        .collect();
    let batch = QuestionBatch {
        id,
        run_id: run_id.into(),
        request_id: request_id.into(),
        input,
        question_ids: questions.iter().map(|q| q.id.clone()).collect(),
        version: 1,
        submissions: vec![],
    };
    Ok(QuestionBatchView { batch, questions })
}

/// One observed outage of a named local execution host. Its identity and owner
/// dismissal survive browser views and hub restarts until an observed reconnect.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostOutage {
    pub id: String,
    pub started_ms: u64,
    pub dismissed: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StateData {
    /// Attention-queue items the owner acknowledged, by item id, with the item's
    /// version when acknowledged. An item stays in its workstream's Needs you.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub queue_acks: std::collections::BTreeMap<String, u64>,
    /// Runs archived without verifying their process, by run ID. Kept on
    /// Restore so the warning and blocker return; removed with the run.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub unverified_archives: std::collections::BTreeMap<String, ArchiveOverrides>,
    #[serde(default)]
    pub continuation_receipts: std::collections::BTreeMap<String, crate::continuation::Receipt>,
    #[serde(default)]
    pub retired_runs: std::collections::BTreeMap<String, crate::deletion::RetiredRun>,

    /// Effective launch defaults loaded from config.json; not duplicated in state.
    #[serde(skip)]
    pub launch_defaults: crate::settings::LaunchDefaults,
    /// Set by the running hub, for the build commander's launch prompt.
    #[serde(skip)]
    pub hub_cli: Option<crate::build_commander::HubCli>,
    #[serde(skip)]
    pub remote_config_epochs: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub question_batches: Vec<QuestionBatch>,
    /// Deleted records reserve their last slug in the original uniqueness scope.
    #[serde(default)]
    pub project_slug_tombstones: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub workstream_slug_tombstones:
        std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    /// High-water marks survive run removal. Keys are permanent workstream IDs.
    #[serde(default)]
    pub run_kind_counters:
        std::collections::BTreeMap<String, std::collections::BTreeMap<AgentKind, u64>>,
    #[serde(default)]
    pub herdr_targets_migrated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub herdr_workspaces: Vec<WorkspaceBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub herdr_workspace_intents: Vec<WorkspaceIntent>,
    #[serde(default)]
    pub local_herdr_target: Option<crate::herdr::HerdrTarget>,
    #[serde(default)]
    pub ledger_error: Option<String>,
    #[serde(default)]
    pub planning: crate::planning::PlanningData,
    #[serde(default)]
    pub remote_answer_receipts: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub remote_sync_cursors: std::collections::BTreeMap<String, u64>,
    #[serde(default)]
    pub remote_event_ids: std::collections::BTreeSet<String>,

    #[serde(default)]
    pub push_reports: Vec<crate::provenance::PushReport>,
    /// Branches and PRs live runs have said they are working on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub work_claims: Vec<crate::work::WorkClaim>,
    /// Accepted agent messages, for rate limits and retries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sent_messages: Vec<crate::messages::SentMessage>,
    /// Open waits, and closed ones for a day.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<crate::waits::Wait>,
    #[serde(default)]
    pub artifact_data: crate::artifacts::ArtifactData,
    #[serde(default)]
    pub ledger_outbox: Vec<crate::ledger::LedgerEvent>,
    /// Read only, from state files written before tombstones lived in the
    /// ledger. Converted to ledger tombstones when the store opens its ledger,
    /// then dropped from `state.json`.
    #[serde(default, rename = "ledger_deleted", skip_serializing)]
    legacy_ledger_deleted: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub host_outages: std::collections::BTreeMap<String, HostOutage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<crate::workflow::Workflow>,
    #[serde(default)]
    pub runs: Vec<Run>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<Project>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workstreams: Vec<Workstream>,
    #[serde(default)]
    pub questions: Vec<Question>,
    #[serde(default)]
    pub hosts: Vec<HostRecord>,
    /// Recipient-run delivery records in arrival order. Bodies live only here
    /// and in single-run detail; summaries, logs and the ledger never carry them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deliveries: Vec<Delivery>,
    /// Edit history of queued owner prompts, by request ID. Absent means the
    /// prompt was never edited. Pruned with its record.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub delivery_edits: std::collections::BTreeMap<String, DeliveryEdit>,
}

/// A queued prompt was edited: a new revision under the same request ID.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeliveryEdit {
    /// 0 is the original text; each edit adds one.
    pub revision: u32,
    pub edited_ms: u64,
    /// The head is not claimed before this time, so an owner who is still
    /// correcting a prompt is not overtaken by the send. Not shown to the owner.
    pub hold_until_ms: u64,
    /// Salted hash of the text first queued under this ID, never the text:
    /// a retry whose reply was lost still finds its record after an edit.
    #[serde(default)]
    pub original_hash: String,
}

/// A delivery record as the owner sees it: the record plus its revision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeliveryView {
    #[serde(flatten)]
    pub delivery: Delivery,
    /// Number of edits; 0 means "as first queued".
    #[serde(default)]
    pub revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_ms: Option<u64>,
}

impl std::ops::Deref for DeliveryView {
    type Target = Delivery;
    fn deref(&self) -> &Delivery {
        &self.delivery
    }
}

/// Most prompts that may wait for one run.
pub const DELIVERY_QUEUE_CAP: usize = 5;
const QUEUE_ACK_CAP: usize = 2000;
/// Terminal records (delivered, failed, dropped, dismissed) kept per run; the
/// newest by arrival survive and live records are never pruned.
pub const DELIVERY_TERMINAL_CAP: usize = 20;
/// Largest accepted prompt body, in bytes.
pub const DELIVERY_MAX_BYTES: usize = 8 * 1024;
/// After an edit the head is held this long before it can be claimed.
pub const DELIVERY_EDIT_HOLD_MS: u64 = 2_000;
/// A prompt already submitted keeps the next one back this long, so a pane that
/// has not yet shown its new turn is never mistaken for an idle one.
pub const DELIVERY_SETTLE_MS: u64 = 4_000;
/// A submission whose turn is never observed becomes `unknown` after this long.
pub const DELIVERY_OBSERVE_MS: u64 = 60_000;
/// A submission never stays open longer than this, observed or not.
pub const DELIVERY_CAP_MS: u64 = 600_000;

/// Who authored a delivery. `Owner` comes only from the owner endpoints and
/// `Agent` only from another run's message; the latter, like the unused
/// `Event` and `Handoff`, carries no owner authority.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryOrigin {
    Owner,
    Agent,
    Event,
    Handoff,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Queued,
    /// Intent is saved; input may already be on its way.
    Submitting,
    /// Sent to the terminal. Receipt is not confirmed.
    Submitted,
    /// A turn was observed after submission.
    Delivered,
    /// Proven that nothing was sent.
    Failed,
    /// An attempt may have reached the terminal. Never retried.
    Unknown,
    Dropped,
}

/// One frozen prompt for one recipient run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Delivery {
    pub request_id: String,
    pub run_id: String,
    pub origin: DeliveryOrigin,
    /// The sending run of an `agent` message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_run: Option<String>,
    pub state: DeliveryState,
    pub content: String,
    /// SHA-256 of `salt` and the content. The salt stays in state, so a short
    /// prompt cannot be confirmed by hashing guesses against the ledger.
    pub content_hash: String,
    #[serde(default)]
    pub salt: String,
    pub created_ms: u64,
    pub updated_ms: u64,
    /// Why the record is in this state, or why it waits.
    #[serde(default)]
    pub detail: String,
    /// The owner dismissed an `unknown` record; it stays unknown but no longer blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_ms: Option<u64>,
    /// Where the pane's turn counter stood just before the text was typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_mark: Option<TurnMark>,
}

/// A pane's state-change counter just before input. It is read by whoever
/// types: the hub for a local run, the spoke for a remote one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TurnMark {
    pub terminal_id: String,
    pub state_change_seq: u64,
}
impl TurnMark {
    pub fn of(pane: &Pane) -> Option<Self> {
        Some(Self {
            terminal_id: pane.terminal_id.clone()?,
            state_change_seq: pane.state_change_seq?,
        })
    }
    /// Herdr completed a turn in the same terminal after this mark.
    fn completed_since(&self, pane: &Pane) -> bool {
        pane.terminal_id.as_ref() == Some(&self.terminal_id)
            && pane
                .completion_seq
                .is_some_and(|seq| seq > self.state_change_seq)
    }
}

impl Delivery {
    /// A new record waiting for its turn in `run_id`'s queue.
    pub(crate) fn queued(
        request_id: &str,
        run_id: &str,
        origin: DeliveryOrigin,
        content: &str,
    ) -> Self {
        let now = now_ms();
        let salt = crate::random_hex(16);
        Self {
            request_id: request_id.into(),
            run_id: run_id.into(),
            origin,
            from_run: None,
            state: DeliveryState::Queued,
            content: content.into(),
            content_hash: crate::sha256_hex(format!("{salt}\0{content}").as_bytes()),
            salt,
            created_ms: now,
            updated_ms: now,
            detail: "Queued until the run is verified idle".into(),
            dismissed_ms: None,
            turn_mark: None,
        }
    }
    /// An unknown attempt the owner has not dismissed.
    pub fn unresolved_unknown(&self) -> bool {
        self.state == DeliveryState::Unknown && self.dismissed_ms.is_none()
    }
    /// Records that hold everything behind them in strict FIFO order.
    fn holds_queue(&self) -> bool {
        matches!(
            self.state,
            DeliveryState::Queued | DeliveryState::Submitting | DeliveryState::Submitted
        ) || self.unresolved_unknown()
    }
}

/// What a run's queue is on: an attempt that has not settled, else the oldest
/// queued owner prompt, else the oldest queued agent message.
fn queue_head<'a>(deliveries: &'a [Delivery], run_id: &str) -> Option<&'a Delivery> {
    // `false` sorts first, and ties keep arrival order.
    deliveries
        .iter()
        .filter(|d| d.run_id == run_id && d.holds_queue())
        .min_by_key(|d| {
            (
                d.state == DeliveryState::Queued,
                d.origin != DeliveryOrigin::Owner,
            )
        })
}

/// Why input to a run's pane has to wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputHold {
    OwnerPrompt,
    SavedAnswer,
}
impl InputHold {
    pub fn reason(self) -> &'static str {
        match self {
            Self::OwnerPrompt => "A prompt is being delivered",
            Self::SavedAnswer => "A saved answer is being delivered",
        }
    }
}

impl StateData {
    /// The run `id`, then each run the hub recorded as replacing it, in order.
    /// A run resumed since it was replaced holds its own conversation again, so
    /// the chain ends there.
    pub fn replacement_chain<'a>(&'a self, id: &str) -> impl Iterator<Item = &'a Run> {
        let find = move |id: &str| self.runs.iter().find(|r| r.id == id);
        std::iter::successors(find(id), move |run| {
            find(run.replaced_by.as_deref()?).filter(|_| self.superseded(run))
        })
    }

    /// Whether `run` was replaced and has not been resumed since, which would
    /// give it a conversation of its own again. A confirmed Resume drops
    /// `replaced_by`. A Resume that holds while the link remains counts only if
    /// newer than the successor, and not at all once the successor is deleted.
    pub fn superseded(&self, run: &Run) -> bool {
        let Some(next_id) = run.replaced_by.as_deref() else {
            return false;
        };
        let next = self.runs.iter().find(|r| r.id == next_id);
        next.is_none_or(|next| {
            run.held_resume()
                .is_none_or(|resume| resume.at_ms < next.created_ms)
        })
    }

    /// Saved state may hold confirmed Resumes that still carry `replaced_by`,
    /// which would show them as replaced once the successor is deleted.
    fn drop_resumed_replacement_links(&mut self) -> bool {
        let resumed: Vec<String> = self
            .runs
            .iter()
            .filter(|run| {
                run.replaced_by.is_some()
                    && !self.superseded(run)
                    && run.held_resume().is_some_and(|a| a.confirmed_ms.is_some())
            })
            .map(|run| run.id.clone())
            .collect();
        for run in self.runs.iter_mut().filter(|r| resumed.contains(&r.id)) {
            run.replaced_by = None;
        }
        !resumed.is_empty()
    }

    /// An unknown owner prompt the owner has not dismissed: the existing
    /// uncertain-input attention condition.
    pub fn unresolved_prompt(&self, run_id: &str) -> bool {
        self.deliveries
            .iter()
            .any(|d| d.run_id == run_id && d.unresolved_unknown())
    }

    /// An owner prompt is being typed, awaits its first turn, or was delivered
    /// so recently that the pane may still read idle. No other input source may
    /// type into the pane meanwhile.
    ///
    /// A `Submitted` prompt holds only until `DELIVERY_OBSERVE_MS` of wall
    /// clock, so a turn that is never observed cannot keep Exit and auto-close
    /// held indefinitely. That is not when the record settles: it becomes
    /// `unknown` at the first observed tick after that age (`expire_submitted`),
    /// or at `DELIVERY_CAP_MS` if the pane is never observed (`cap_submitted`).
    /// The delivery itself still resolves as before. A clock earlier than the
    /// stamp reads as age 0 and holds.
    pub fn prompt_in_flight(&self, run_id: &str, now: u64) -> bool {
        self.deliveries.iter().any(|d| {
            d.run_id == run_id
                && match d.state {
                    DeliveryState::Submitting => true,
                    DeliveryState::Submitted => {
                        now.saturating_sub(d.updated_ms) < DELIVERY_OBSERVE_MS
                    }
                    DeliveryState::Delivered => {
                        now.saturating_sub(d.updated_ms) < DELIVERY_SETTLE_MS
                    }
                    _ => false,
                }
        })
    }

    /// A saved-answer wake has claimed the pane and has not recorded how it ended.
    pub fn wake_sending(&self, run_id: &str) -> bool {
        self.questions
            .iter()
            .any(|q| q.run_id == run_id && q.wake_outcome == Some(InputOutcome::Sending))
    }

    /// Input is being typed into the run's pane right now: an owner prompt in
    /// `Submitting`, or a saved-answer wake in `Sending`. Esc is the one
    /// control that must not land in the middle of that; once the text is in
    /// (`Submitted`) Esc is how the owner stops the turn it started.
    pub fn typing_hold(&self, run_id: &str) -> Option<InputHold> {
        if self
            .deliveries
            .iter()
            .any(|d| d.run_id == run_id && d.state == DeliveryState::Submitting)
        {
            Some(InputHold::OwnerPrompt)
        } else if self.wake_sending(run_id) {
            Some(InputHold::SavedAnswer)
        } else {
            None
        }
    }
}

/// Drop records of deleted runs, then keep only the newest
/// `DELIVERY_TERMINAL_CAP` terminal records per run (by arrival). Live records
/// are never pruned.
fn prune_deliveries(data: &mut StateData) {
    if data.deliveries.is_empty() {
        data.delivery_edits.clear();
        return;
    }
    let runs: std::collections::HashSet<&str> = data.runs.iter().map(|r| r.id.as_str()).collect();
    let mut kept: std::collections::HashMap<(String, DeliveryOrigin), usize> = Default::default();
    let mut keep = vec![true; data.deliveries.len()];
    for (i, d) in data.deliveries.iter().enumerate().rev() {
        if !runs.contains(d.run_id.as_str()) {
            keep[i] = false;
            continue;
        }
        let live = matches!(
            d.state,
            DeliveryState::Queued | DeliveryState::Submitting | DeliveryState::Submitted
        ) || d.unresolved_unknown();
        if !live {
            let n = kept.entry((d.run_id.clone(), d.origin)).or_default();
            *n += 1;
            keep[i] = *n <= DELIVERY_TERMINAL_CAP;
        }
    }
    let mut it = keep.into_iter();
    data.deliveries.retain(|_| it.next().unwrap_or(true));
    let ids: std::collections::HashSet<&str> = data
        .deliveries
        .iter()
        .map(|d| d.request_id.as_str())
        .collect();
    data.delivery_edits
        .retain(|id, _| ids.contains(id.as_str()));
}

/// The size and character rules every owner prompt body obeys, new or edited.
pub(crate) fn check_prompt_text(content: &str) -> Result<()> {
    anyhow::ensure!(!content.trim().is_empty(), "The prompt is empty");
    anyhow::ensure!(
        content.len() <= DELIVERY_MAX_BYTES,
        "The prompt is {} bytes; the limit is {DELIVERY_MAX_BYTES}",
        content.len()
    );
    anyhow::ensure!(
        content
            .chars()
            .all(|c| !c.is_control() || c == '\n' || c == '\t'),
        "The prompt contains a control character; only newline and tab are allowed"
    );
    Ok(())
}

/// The two runs a replaced conversation leaves: the archived one and its successor.
pub struct Replacement {
    pub old: Run,
    pub new: Run,
}

pub struct Store {
    path: PathBuf,
    /// Where `ledger.jsonl` lives; beside `state.json` unless set.
    ledger_override: Option<PathBuf>,
    /// `registry.toml` when it exists: it then owns projects, workstreams and
    /// workflows, and `state.json` stops carrying them.
    registry: Option<crate::registry::RegistryHandle>,
    committed: StateData,
    /// In memory only: which GitHub watch health log lines were already written.
    watch_log_gate: crate::ledger::WatchLogGate,
    /// In memory only: set while the last state write landed but its directory
    /// sync failed. Cleared by the next write whose sync succeeds.
    durability_warning: Option<String>,
    /// In memory only (no persisted field): when a saved-answer wake was last
    /// typed into each run's pane, so the next owner prompt waits out the
    /// settle window instead of landing right behind it.
    wake_typed_ms: std::collections::HashMap<String, u64>,
    history_deleted: std::sync::Arc<std::collections::BTreeSet<String>>,
    pub data: StateData,
}

fn clean_name(raw: &str, what: &str) -> Result<String> {
    let name = raw.trim();
    if name.is_empty() {
        bail!("{what} name must not be empty");
    }
    if name.chars().count() > MAX_NAME {
        bail!("{what} name must be at most {MAX_NAME} characters");
    }
    Ok(name.to_string())
}

fn clean_text(raw: &str, what: &str, max: usize) -> Result<String> {
    let t = raw.trim();
    if t.is_empty() {
        bail!("{what} must not be empty");
    }
    if t.chars().count() > max {
        bail!("{what} must be at most {max} characters");
    }
    Ok(t.to_string())
}

/// Slugs are exact references; generation is the only place normalization occurs.
fn allocate_slug(
    name: &str,
    fallback: &str,
    supplied: Option<&str>,
    used: &std::collections::BTreeSet<String>,
) -> Result<String> {
    if let Some(slug) = supplied {
        let valid = !slug.is_empty()
            && slug.len() <= 40
            && !slug.starts_with('-')
            && !slug.ends_with('-')
            && !slug.contains("--")
            && slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        anyhow::ensure!(valid, "slug must contain lowercase ASCII letters, digits and single internal hyphens, at most 40 characters");
        anyhow::ensure!(
            !used.contains(slug),
            "slug '{slug}' is already reserved in this scope"
        );
        return Ok(slug.into());
    }
    let ascii = deunicode::deunicode(name).to_ascii_lowercase();
    let base = ascii
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let base = if base.is_empty() { fallback } else { &base };
    for n in 1.. {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!("-{n}")
        };
        let stem = base[..base.len().min(40 - suffix.len())].trim_end_matches('-');
        let candidate = format!("{stem}{suffix}");
        if !used.contains(&candidate) {
            return Ok(candidate);
        }
    }
    unreachable!()
}

impl Store {
    /// Load `state.json` from `path`, or start empty if it does not exist,
    /// with the ledger beside it and no registry (the standalone store).
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        Self::open_full(path, None, None)
    }

    /// The one full entry point. When `loaded` holds a registry it owns
    /// projects, workstreams and workflows instead of `state.json`; a registry
    /// that omits an entry `state.json` still holds refuses to open and is
    /// never rewritten. The ledger is at `ledger` from the start (so the
    /// outbox a previous run left is flushed to the right file), or beside
    /// `state.json` when `None`.
    pub fn open_full(
        path: impl Into<PathBuf>,
        loaded: Option<(crate::registry::RegistryHandle, crate::registry::Registry)>,
        ledger: Option<PathBuf>,
    ) -> Result<Self> {
        let path = path.into();
        let mut data: StateData = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} is not valid state JSON", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => StateData::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let registry = match loaded {
            Some((handle, loaded)) => {
                fn missing<'a, T>(
                    held: &'a [T],
                    id: impl Fn(&T) -> &str,
                    listed: &[T],
                ) -> Vec<&'a str> {
                    let listed: Vec<&str> = listed.iter().map(&id).collect();
                    held.iter()
                        .map(id)
                        .filter(|held| !listed.contains(held))
                        .collect()
                }
                let mut missing_ids = missing(&data.projects, |p| &p.id, &loaded.projects);
                missing_ids.extend(missing(&data.workstreams, |w| &w.id, &loaded.workstreams));
                missing_ids.extend(missing(&data.workflows, |w| &w.id, &loaded.workflows));
                if !missing_ids.is_empty() {
                    bail!(
                        "{} does not list entries that state.json still holds: {}. Add them to the registry (or remove the registry) before starting; nothing was changed",
                        handle.lock().path.display(),
                        missing_ids.join(", ")
                    );
                }
                data.projects = loaded.projects;
                data.workstreams = loaded.workstreams;
                data.workflows = loaded.workflows;
                Some(handle)
            }
            None => None,
        };
        let mut store = Self {
            path,
            registry,
            ledger_override: ledger,
            durability_warning: None,
            wake_typed_ms: Default::default(),
            committed: data.clone(),
            watch_log_gate: Default::default(),
            history_deleted: Default::default(),
            data,
        };
        store.adopt_ledger_deletions();
        store.flush_ledger();
        // A hub that died mid-launch cannot know how the launch ended.
        let mut dirty = store.migrate_slugs();
        dirty |= store.migrate_run_names()?;
        dirty |= store.data.drop_resumed_replacement_links();
        for map in &mut store.data.planning.maps {
            dirty |= map.migrate_attention_age();
        }
        for r in &mut store.data.runs {
            let auto_close_intent = r
                .auto_close
                .request_id
                .as_ref()
                .is_some_and(|id| r.control_actions.iter().any(|a| &a.request_id == id));
            dirty |= r.auto_close.on_restart(now_ms(), auto_close_intent);
            if !store.data.herdr_targets_migrated
                && r.herdr_target.is_none()
                && !r.herdr_session.trim().is_empty()
                && (r.host == LOCAL_HOST || r.spoke_id.is_some())
            {
                r.herdr_target = Some(crate::herdr::HerdrTarget::tui(&r.herdr_session));
                dirty = true;
            }
            if matches!(r.status, RunStatus::Launching | RunStatus::Unknown)
                && matches!(
                    r.source_stage,
                    Some(
                        crate::planning::SourceStage::Preparing
                            | crate::planning::SourceStage::Claimed
                    )
                )
            {
                r.status = RunStatus::Failed;
                r.detail =
                    "Source launch stopped before any Herdr launch attempt; nothing started".into();
                dirty = true;
            }
            // Before the line-limit refusal was classified, a refused fresh start
            // was stored as Unknown. Herdr rejects such a line before queuing
            // input, so the recorded refusal proves nothing reached the shell.
            if r.status == RunStatus::Unknown
                && r.continuations.is_empty()
                && r.agent_session.is_none()
                && r.detail.contains("`herdr agent start`")
                && crate::herdr::is_line_limit_refusal(&r.detail)
            {
                r.status = RunStatus::Failed;
                r.start_refused_before_input = true;
                r.detail = format!(
                    "Launch refused before any input reached the shell: {}",
                    r.detail.trim_start_matches("Launch outcome unknown: ")
                );
                dirty = true;
            }
            if r.status == RunStatus::Launching {
                r.status = RunStatus::Unknown;
                r.awaiting_owner = None;
                r.detail = "Launch outcome unknown: the hub stopped while launching".into();
                dirty = true;
            }
            if r.launch_prompt_outcome == Some(InputOutcome::Sending) {
                r.launch_prompt_outcome = Some(InputOutcome::DeliveryUnknown);
                dirty = true;
            }
            for attempt in &mut r.control_actions {
                if attempt.unsettled() {
                    attempt.outcome = crate::run_controls::Outcome::Uncertain;
                    attempt.detail =
                        "Hub restarted; reconcile observation without resending".into();
                    dirty = true;
                }
            }
            if let Some(decision) = &mut r.trust_decision {
                if matches!(
                    decision.outcome,
                    InputOutcome::Sending | InputOutcome::Submitted
                ) {
                    decision.outcome = InputOutcome::DeliveryUnknown;
                    dirty = true;
                }
            }
        }
        if !store.data.herdr_targets_migrated {
            for host in &mut store.data.hosts {
                if host.herdr_target.is_none() {
                    if let Some(status) = &host.link_status {
                        if host.spoke_id.is_some() && host.spoke_id == status.spoke_id {
                            host.herdr_target = status
                                .herdr_session
                                .as_ref()
                                .filter(|s| !s.trim().is_empty())
                                .map(crate::herdr::HerdrTarget::tui);
                        }
                    }
                }
            }
            store.data.herdr_targets_migrated = true;
            dirty = true;
        }
        for q in &mut store.data.questions {
            if q.wake_outcome == Some(InputOutcome::Sending) {
                q.wake_outcome = Some(InputOutcome::DeliveryUnknown);
                dirty = true;
            }
        }
        // Queued prompts resume. One that was being sent may have reached the
        // terminal, and attempted input is never sent again.
        for d in &mut store.data.deliveries {
            if d.state == DeliveryState::Submitting {
                d.state = DeliveryState::Unknown;
                d.updated_ms = now_ms();
                d.detail =
                    "The hub stopped while sending; the prompt may have reached the pane and will not be sent again"
                        .into();
                dirty = true;
            }
        }
        if dirty {
            store.save()?;
        }
        Ok(store)
    }

    /// State and its event outbox commit atomically. Ledger failure never loses an outcome.
    pub(crate) fn save(&mut self) -> Result<()> {
        prune_deliveries(&mut self.data);
        crate::work::prune_claims(&mut self.data);
        crate::messages::prune_sent(&mut self.data);
        crate::waits::prune_waits(&mut self.data);
        let old_pending = self.data.ledger_outbox.clone();
        self.data
            .ledger_outbox
            .extend(crate::ledger::changes(&self.committed, &self.data));
        let result = self.write_state();
        if let Err(e) = result {
            self.data.ledger_outbox = old_pending;
            return Err(e);
        }
        // Log only what was written: a failed save logs nothing and its retry logs
        // the transition once.
        for event in crate::ledger::watch_health_log_events(
            &self.committed,
            &self.data,
            &mut self.watch_log_gate,
            now_ms(),
        ) {
            event.emit();
        }
        for event in crate::ledger::run_log_events(&self.committed, &self.data) {
            event.emit();
        }
        self.committed = self.data.clone();
        self.flush_ledger();
        Ok(())
    }
    /// The owner-visible storage warning: the ledger status plus any
    /// unconfirmed state-file durability. Not persisted.
    pub fn storage_warning(&self) -> Option<String> {
        match (&self.data.ledger_error, &self.durability_warning) {
            (None, None) => None,
            (Some(ledger), None) => Some(ledger.clone()),
            (None, Some(durability)) => Some(durability.clone()),
            (Some(ledger), Some(durability)) => Some(format!("{ledger}; {durability}")),
        }
    }
    fn write_state(&mut self) -> Result<()> {
        let mut registry_written = None;
        let mut registry_sync = None;
        let mut guard = self.registry.as_ref().map(|handle| handle.lock());
        // The registry owns these; state.json keeps only live runtime identity.
        // Moved out for the one serialization and straight back.
        let held = guard.is_some().then(|| {
            (
                std::mem::take(&mut self.data.projects),
                std::mem::take(&mut self.data.workstreams),
                std::mem::take(&mut self.data.workflows),
            )
        });
        let bytes = serde_json::to_vec_pretty(&self.data);
        if let Some((projects, workstreams, workflows)) = held {
            self.data.projects = projects;
            self.data.workstreams = workstreams;
            self.data.workflows = workflows;
        }
        let bytes = bytes?;
        if let Some(file) = guard.as_deref() {
            // Run-status saves and acks leave the registry's entries as loaded
            // or last written: skip the clone and the render.
            let registry_changed = self.data.projects != self.committed.projects
                || self.data.workstreams != self.committed.workstreams
                || self.data.workflows != self.committed.workflows;
            let text = if registry_changed {
                crate::registry::render(
                    Some(&file.text),
                    &crate::registry::Registry {
                        projects: self.data.projects.clone(),
                        workstreams: self.data.workstreams.clone(),
                        workflows: self.data.workflows.clone(),
                        ..Default::default()
                    },
                )?
            } else {
                file.text.clone()
            };
            if text != file.text {
                let on_disk = std::fs::read_to_string(&file.path).unwrap_or_default();
                if on_disk != file.text {
                    bail!(
                        "{} changed while the hub was running; restart the hub to load it. Nothing was saved",
                        file.path.display()
                    );
                }
                let replaced = crate::durable::replace(
                    &file.path,
                    text.as_bytes(),
                    crate::durable::Temp::Fixed("toml.tmp"),
                )?;
                registry_sync = replaced.sync_error().map(|e| format!("{e:#}"));
                registry_written = Some(text);
            }
        }
        let replaced = match crate::durable::replace(
            &self.path,
            &bytes,
            crate::durable::Temp::Fixed("json.tmp"),
        ) {
            Ok(replaced) => replaced,
            Err(error) => {
                // Put the registry back so the two files still agree.
                if let (Some(file), Some(_)) = (guard.as_deref(), &registry_written) {
                    if let Err(restore) = crate::durable::replace(
                        &file.path,
                        file.text.as_bytes(),
                        crate::durable::Temp::Fixed("toml.tmp"),
                    ) {
                        eprintln!(
                            "Could not restore {} after a failed state write: {restore:#}",
                            file.path.display()
                        );
                    }
                }
                return Err(error);
            }
        };
        if let (Some(file), Some(text)) = (guard.as_deref_mut(), registry_written) {
            file.text = text;
        }
        // The rename landed, so disk now holds the new state. Rolling memory
        // back would make them disagree: keep the change and report that its
        // durability is unconfirmed until a later write syncs. (Settings and
        // service records instead restore the old file, so they roll back.)
        self.durability_warning = match replaced.sync_error() {
            None => registry_sync.map(|error| {
                let message = format!(
                    "Durability not confirmed: registry was written but its directory sync failed ({error}); recent changes may not survive a power loss"
                );
                eprintln!("{message}");
                message
            }),
            Some(error) => {
                let message = format!(
                    "Durability not confirmed: state {} was written but its directory sync failed ({error:#}); recent changes may not survive a power loss",
                    self.path.display()
                );
                eprintln!("{message}");
                Some(message)
            }
        };
        Ok(())
    }
    fn flush_ledger(&mut self) {
        if self.data.ledger_outbox.is_empty() && self.data.ledger_error.is_none() {
            return;
        }
        let previous_error = self.data.ledger_error.take();
        if !self.data.ledger_outbox.is_empty() {
            match crate::ledger::flush(&self.ledger_path(), &self.data.ledger_outbox) {
                Ok(()) => {
                    self.data.ledger_outbox.clear();
                    self.committed.ledger_outbox.clear();
                }
                Err(error) => {
                    self.data.ledger_error = Some(format!("Ledger not recording: {error:#}"));
                }
            }
        }
        if let Some(error) = &self.data.ledger_error {
            if Some(error) != previous_error.as_ref() {
                eprintln!("{error}");
            }
        }
        if previous_error != self.data.ledger_error {
            if let Err(error) = self.write_state() {
                // The first commit retains the outbox; the append replays on restart.
                eprintln!("could not persist ledger checkpoint: {error:#}");
            }
            self.committed.ledger_error = self.data.ledger_error.clone();
        }
    }
    pub fn ledger_path(&self) -> PathBuf {
        self.ledger_override
            .clone()
            .unwrap_or_else(|| self.path.with_file_name("ledger.jsonl"))
    }
    /// Load the ledger's tombstones, and move any legacy `ledger_deleted` ids
    /// out of `state.json` into the ledger. The ledger is scanned once.
    fn adopt_ledger_deletions(&mut self) {
        let path = self.ledger_path();
        let read = crate::ledger::tombstones(&path);
        let readable = read.is_ok();
        let mut hidden = read.unwrap_or_default();
        if !self.data.legacy_ledger_deleted.is_empty() {
            // The tombstones just read are the known set: no second read.
            let known = readable.then_some(&hidden);
            match crate::ledger::tombstone_unless(&path, &self.data.legacy_ledger_deleted, known) {
                Ok(()) => {
                    self.data.legacy_ledger_deleted.clear();
                    if let Err(error) = self.write_state() {
                        eprintln!("could not drop converted deletions from state: {error:#}");
                    }
                    self.committed.legacy_ledger_deleted.clear();
                }
                Err(error) => eprintln!(
                    "could not write ledger tombstones for earlier deletions; they stay hidden and will be retried: {error:#}"
                ),
            }
        }
        hidden.extend(self.data.legacy_ledger_deleted.iter().cloned());
        self.history_deleted = std::sync::Arc::new(hidden);
    }
    pub fn ledger_events(&self) -> Result<Vec<crate::ledger::LedgerEvent>> {
        Ok(self.ledger_read()?.events)
    }
    pub(crate) fn ledger_read(&self) -> Result<crate::ledger::LedgerRead> {
        let mut ledger = crate::ledger::read_with_count(&self.ledger_path())?;
        ledger
            .events
            .retain(|e| !self.history_deleted.contains(&e.id));
        Ok(ledger)
    }
    pub(crate) fn history_deletions(&self) -> std::sync::Arc<std::collections::BTreeSet<String>> {
        self.history_deleted.clone()
    }
    /// Hide a history entry by appending a tombstone to the ledger. This hides;
    /// it never erases: the entry's text stays in `ledger.jsonl`.
    pub fn delete_ledger_event(&mut self, id: &str) -> Result<()> {
        if self.history_deleted.contains(id) {
            return Ok(());
        }
        anyhow::ensure!(
            self.data.ledger_outbox.iter().any(|e| e.id == id)
                || crate::ledger::contains(&self.ledger_path(), id)?,
            "unknown ledger event {id}"
        );
        crate::ledger::tombstone_unless(
            &self.ledger_path(),
            [&id.to_string()],
            Some(&self.history_deleted),
        )?;
        std::sync::Arc::make_mut(&mut self.history_deleted).insert(id.into());
        Ok(())
    }

    /// Register `id` at SSH `target`, keeping any identity already pinned.
    pub fn upsert_host(&mut self, id: &str, target: &str) -> Result<()> {
        match self.data.hosts.iter_mut().find(|h| h.id == id) {
            Some(h) if h.target == target => return Ok(()),
            Some(h) => h.target = target.to_string(),
            None => self.data.hosts.push(HostRecord {
                herdr_target: None,
                id: id.to_string(),
                target: target.to_string(),
                spoke_id: None,
                link_status: None,
            }),
        }
        self.save()
    }

    /// Pin (or with `None`, unpin) the spoke identity of host `id`.
    pub fn set_host_pin(&mut self, id: &str, spoke_id: Option<&str>) -> Result<()> {
        let index = self
            .data
            .hosts
            .iter()
            .position(|h| h.id == id)
            .with_context(|| format!("unknown host {id}"))?;
        let h = &mut self.data.hosts[index];
        let previous = h.clone();
        if h.spoke_id.as_deref() != spoke_id {
            h.spoke_id = spoke_id.map(str::to_string);
            h.herdr_target = None;
        }
        if let Err(e) = self.save() {
            self.data.hosts[index] = previous;
            return Err(e);
        }
        Ok(())
    }

    pub fn set_host_status(&mut self, id: &str, status: &crate::host::LinkStatus) -> Result<()> {
        let index = self
            .data
            .hosts
            .iter()
            .position(|h| h.id == id)
            .with_context(|| format!("unknown host {id}"))?;
        let previous_target = self.data.hosts[index].herdr_target.clone();
        if self.data.hosts[index].herdr_target.is_none()
            && status.state == crate::host::HostState::Connected
            && status.spoke_id.is_some()
            && status.spoke_id == self.data.hosts[index].spoke_id
        {
            self.data.hosts[index].herdr_target = status.herdr_target.clone();
        }
        let previous = self.data.hosts[index].link_status.replace(status.clone());
        if let Err(e) = self.save() {
            self.data.hosts[index].link_status = previous;
            self.data.hosts[index].herdr_target = previous_target;
            return Err(e);
        }
        Ok(())
    }

    /// Workstream ids that runs refer to but the registry does not hold, with
    /// how many runs each has. History stays visible under these; nothing is
    /// deleted or created for them.
    pub fn unknown_workstreams(&self) -> std::collections::BTreeMap<String, usize> {
        let mut unknown = std::collections::BTreeMap::new();
        if self.registry.is_none() {
            return unknown;
        }
        for run in &self.data.runs {
            if !self.has_workstream(&run.workstream_id) {
                *unknown.entry(run.workstream_id.clone()).or_default() += 1;
            }
        }
        unknown
    }

    pub fn has_workstream(&self, id: &str) -> bool {
        self.data.workstreams.iter().any(|w| w.id == id)
    }

    /// Record a new run in `launching` state.
    pub fn create_run(
        &mut self,
        workstream_id: &str,
        cli: &str,
        cwd: &str,
        herdr_session: &str,
    ) -> Result<Run> {
        self.create_run_with_launch(workstream_id, cli, cwd, herdr_session, None)
    }

    pub fn create_run_on(
        &mut self,
        host: &str,
        workstream_id: &str,
        cli: &str,
        cwd: &str,
        herdr_session: &str,
    ) -> Result<Run> {
        self.create_named_run_on(
            host,
            workstream_id,
            cli,
            cwd,
            herdr_session,
            AgentKind::None,
        )
    }

    pub fn create_named_run_on(
        &mut self,
        host: &str,
        workstream_id: &str,
        cli: &str,
        cwd: &str,
        session: &str,
        kind: AgentKind,
    ) -> Result<Run> {
        let mut run = self.build_run(workstream_id, cli, cwd, session, None)?;
        run.agent_kind = kind;
        run.host = host.into();
        run.herdr_target = self
            .data
            .hosts
            .iter()
            .find(|h| h.id == host)
            .and_then(|h| h.herdr_target.clone())
            .or_else(|| (host == LOCAL_HOST).then(|| crate::herdr::HerdrTarget::tui(session)));
        run.spoke_id = self
            .data
            .hosts
            .iter()
            .find(|h| h.id == host)
            .and_then(|h| h.spoke_id.clone());
        self.insert_run(run)
    }

    pub fn create_run_with_launch(
        &mut self,
        workstream_id: &str,
        cli: &str,
        cwd: &str,
        herdr_session: &str,
        launch: Option<crate::workflow::EffectiveLaunch>,
    ) -> Result<Run> {
        let run = self.build_run(workstream_id, cli, cwd, herdr_session, launch)?;
        self.insert_run(run)
    }

    pub(crate) fn build_run(
        &self,
        workstream_id: &str,
        cli: &str,
        cwd: &str,
        herdr_session: &str,
        launch: Option<crate::workflow::EffectiveLaunch>,
    ) -> Result<Run> {
        self.data.ensure_active_workstream(workstream_id)?;
        let run = Run {
            native_session: None,
            exit_closure: None,
            reopened_ms: None,
            predecessor_run_id: None,
            continuations: Vec::new(),
            completion_outcome: None,
            completion_identity: None,
            ticket_gate: None,
            auto_close: Default::default(),
            native_approval_pending: false,
            exited_approval_dismissed_ms: None,
            archive_cascade: None,
            replaced_by: None,
            replaces: None,
            control_actions: Vec::new(),
            exited_ms: None,
            archived_ms: None,
            completed_ms: None,
            no_herdr_launch_attempt: false,
            start_refused_before_input: false,
            claim_abandoned: false,
            tab_label: None,
            resume_tab_label: None,
            agent_kind: launch.as_ref().map(|l| l.agent_kind).unwrap_or_default(),
            kind_number: 0,
            custom_name: None,
            herdr_target: if launch.as_ref().is_none_or(|l| l.host == LOCAL_HOST) {
                Some(crate::herdr::HerdrTarget::tui(herdr_session))
            } else {
                self.data
                    .hosts
                    .iter()
                    .find(|h| Some(&h.id) == launch.as_ref().map(|l| &l.host))
                    .and_then(|h| h.herdr_target.clone())
            },
            source_request_id: None,
            source_stage: None,
            source_preview: None,
            workflow_request_id: None,
            launch_prompt_outcome: None,
            delivery_acknowledgements: Default::default(),
            attention_since_ms: None,
            launch: launch.clone(),
            id: format!("run_{}", crate::random_hex(6)),
            workstream_id: workstream_id.to_string(),
            cli: cli.to_string(),
            cwd: cwd.to_string(),
            status: RunStatus::Launching,
            detail: "Creating a Herdr tab".into(),
            herdr_session: herdr_session.to_string(),
            pane_id: None,
            terminal_id: None,
            created_ms: now_ms(),
            adopted: false,
            agent_session: None,
            reported_status: None,
            status_parts: None,
            reported_ms: None,
            awaiting_owner: None,
            trust_decision: None,
            host: launch
                .as_ref()
                .map(|l| l.host.clone())
                .unwrap_or_else(local_host),
            spoke_id: self
                .data
                .hosts
                .iter()
                .find(|h| {
                    h.id == launch
                        .as_ref()
                        .map(|l| l.host.as_str())
                        .unwrap_or(LOCAL_HOST)
                })
                .and_then(|h| h.spoke_id.clone()),
        };
        Ok(run)
    }

    pub(crate) fn insert_run(&mut self, mut run: Run) -> Result<Run> {
        anyhow::ensure!(
            !self.data.retired_runs.contains_key(&run.id),
            "Run capability retired; identity cannot be reused"
        );
        let previous = self.data.run_kind_counters.clone();
        run.kind_number = self.allocate_kind_number(&run.workstream_id, run.agent_kind)?;
        self.data.runs.push(run.clone());
        if let Err(e) = self.save() {
            self.data.runs.pop();
            self.data.run_kind_counters = previous;
            return Err(e);
        }
        Ok(run)
    }

    pub(crate) fn allocate_kind_number(
        &mut self,
        workstream: &str,
        kind: AgentKind,
    ) -> Result<u64> {
        let counter = self
            .data
            .run_kind_counters
            .entry(workstream.into())
            .or_default()
            .entry(kind)
            .or_default();
        *counter = counter
            .checked_add(1)
            .context("agent kind sequence exhausted")?;
        Ok(*counter)
    }

    fn migrate_run_names(&mut self) -> Result<bool> {
        let before = self.data.run_kind_counters.clone();
        for run in &self.data.runs {
            let counter = self
                .data
                .run_kind_counters
                .entry(run.workstream_id.clone())
                .or_default()
                .entry(run.agent_kind)
                .or_default();
            *counter = (*counter).max(run.kind_number);
        }
        let mut order: Vec<_> = self
            .data
            .runs
            .iter()
            .enumerate()
            .filter(|(_, r)| r.kind_number == 0)
            .map(|(i, r)| (r.created_ms, r.id.clone(), i))
            .collect();
        order.sort();
        let changed = !order.is_empty() || self.data.run_kind_counters != before;
        for (_, _, i) in order {
            let run = &self.data.runs[i];
            let ws = run.workstream_id.clone();
            let kind = run.agent_kind;
            let n = self.allocate_kind_number(&ws, kind)?;
            self.data.runs[i].kind_number = n;
        }
        Ok(changed)
    }

    /// Name edits never touch the run's pane, conversation or launch identity.
    pub fn name_run(&mut self, id: &str, kind: AgentKind, name: Option<&str>) -> Result<Run> {
        let requested_name = name;
        let name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(|n| clean_name(n, "run"))
            .transpose()?;
        let i = self
            .data
            .runs
            .iter()
            .position(|r| r.id == id)
            .context("unknown run")?;
        self.transaction(|this| {
            if this.data.runs[i].agent_kind != kind {
                let ws = this.data.runs[i].workstream_id.clone();
                let n = this.allocate_kind_number(&ws, kind)?;
                this.data.runs[i].agent_kind = kind;
                this.data.runs[i].kind_number = n;
            }
            if requested_name.is_some() {
                this.data.runs[i].custom_name = name;
            }
            this.save()?;
            Ok(this.data.runs[i].clone())
        })
    }

    pub fn observe_host(&mut self, session: &str, unreachable: bool) -> Result<Option<HostOutage>> {
        let previous = self.data.host_outages.get(session).cloned();
        if unreachable {
            if previous.is_some() {
                return Ok(previous);
            }
            self.data.host_outages.insert(
                session.into(),
                HostOutage {
                    id: format!("outage_{}", crate::random_hex(8)),
                    started_ms: now_ms(),
                    dismissed: false,
                },
            );
        } else if previous.is_none() {
            return Ok(None);
        } else {
            self.data.host_outages.remove(session);
        }
        if let Err(e) = self.save() {
            if let Some(previous) = previous {
                self.data.host_outages.insert(session.into(), previous);
            } else {
                self.data.host_outages.remove(session);
            }
            return Err(e);
        }
        Ok(self.data.host_outages.get(session).cloned())
    }

    pub fn dismiss_host_outage(&mut self, session: &str, outage_id: &str) -> Result<()> {
        let outage = self
            .data
            .host_outages
            .get_mut(session)
            .context("the host has no current outage")?;
        if outage.id != outage_id {
            bail!("the host outage changed; refresh before dismissing it");
        }
        if outage.dismissed {
            return Ok(());
        }
        outage.dismissed = true;
        if let Err(e) = self.save() {
            self.data.host_outages.get_mut(session).unwrap().dismissed = false;
            return Err(e);
        }
        Ok(())
    }

    pub fn workflow_request(&self, request_id: &str) -> Option<&Run> {
        self.data
            .runs
            .iter()
            .find(|r| r.workflow_request_id.as_deref() == Some(request_id))
    }

    /// Claim a confirmation ID and record its run in the same atomic state write.
    /// A duplicate never launches another process, including after a hub restart.
    pub fn create_workflow_run(
        &mut self,
        request_id: &str,
        settings: crate::workflow::EffectiveLaunch,
        herdr_session: &str,
        options: &crate::workflow::LaunchOptions,
    ) -> Result<(Run, bool)> {
        if self.workflow_request(request_id).is_none() {
            crate::workflow::resolve(&self.data, &settings.workstream_id, options)?;
        }
        self.create_preflighted_workflow_run(request_id, settings, herdr_session, options)
    }
    pub(crate) fn create_preflighted_workflow_run(
        &mut self,
        request_id: &str,
        settings: crate::workflow::EffectiveLaunch,
        herdr_session: &str,
        options: &crate::workflow::LaunchOptions,
    ) -> Result<(Run, bool)> {
        if request_id.is_empty()
            || request_id.len() > 100
            || !request_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            bail!("invalid workflow confirmation ID");
        }
        if let Some(run) = self.workflow_request(request_id) {
            if run.workstream_id != settings.workstream_id
                || run.launch.as_ref() != Some(&settings)
                || !options.agrees_with(&settings)
            {
                bail!("confirmation ID already belongs to different launch settings");
            }
            return Ok((run.clone(), false));
        }
        // Validate and insert under this store lock: a concurrent template edit
        // cannot turn a definitely rejected confirmation into a late accepted run.
        if crate::workflow::resolve_settings(&self.data, &settings.workstream_id, options)?
            != settings
        {
            bail!("launch settings changed; preview again before launching");
        }
        let mut run = self.build_run(
            &settings.workstream_id,
            &settings.cli,
            &settings.cwd,
            herdr_session,
            Some(settings.clone()),
        )?;
        run.workflow_request_id = Some(request_id.into());
        self.insert_run(run).map(|run| (run, true))
    }

    /// Record an adopted, already running agent as a `running` run.
    pub fn adopt_run(
        &mut self,
        workstream_id: &str,
        cli: &str,
        herdr_session: &str,
        pane: &crate::herdr::Pane,
    ) -> Result<Run> {
        self.adopt_named_run(workstream_id, cli, herdr_session, pane, AgentKind::None)
    }

    pub fn adopt_named_run(
        &mut self,
        workstream_id: &str,
        cli: &str,
        herdr_session: &str,
        pane: &crate::herdr::Pane,
        kind: AgentKind,
    ) -> Result<Run> {
        let mut run = self.build_run(
            workstream_id,
            cli,
            pane.cwd.as_deref().unwrap_or(""),
            herdr_session,
            None,
        )?;
        run.agent_kind = kind;
        run.status = RunStatus::Running;
        run.detail = "Adopted a running pane".into();
        run.adopted = true;
        run.pane_id = Some(pane.pane_id.clone());
        run.terminal_id = pane.terminal_id.clone();
        run.agent_session = pane.agent_session.clone();
        self.insert_run(run)
    }

    pub fn workspace_binding(&self, key: &WorkspaceKey) -> Option<WorkspaceBinding> {
        self.data
            .herdr_workspaces
            .iter()
            .find(|b| &b.key == key)
            .cloned()
    }

    pub fn workspace_intent(&self, key: &WorkspaceKey) -> Option<WorkspaceIntent> {
        self.data
            .herdr_workspace_intents
            .iter()
            .find(|i| &i.key == key)
            .cloned()
    }

    /// Acknowledging keeps the larger version, so a late older ack never unhides a
    /// newer occurrence. The newest entries are kept when the map grows past its cap.
    pub fn ack_attention(&mut self, item_id: &str, version: u64) -> Result<()> {
        anyhow::ensure!(
            !item_id.is_empty() && item_id.len() <= 512,
            "attention item id must be 1 to 512 bytes"
        );
        if self
            .data
            .queue_acks
            .get(item_id)
            .is_some_and(|v| *v >= version)
        {
            return Ok(());
        }
        let previous = self.data.queue_acks.clone();
        self.data.queue_acks.insert(item_id.to_string(), version);
        while self.data.queue_acks.len() > QUEUE_ACK_CAP {
            let oldest = self
                .data
                .queue_acks
                .iter()
                .filter(|(k, _)| k.as_str() != item_id)
                .min_by_key(|(_, v)| **v)
                .map(|(k, _)| k.clone())
                .expect("cap exceeds one entry");
            self.data.queue_acks.remove(&oldest);
        }
        let saved = self.save();
        if saved.is_err() {
            self.data.queue_acks = previous;
        }
        saved
    }

    /// Run `change`, which mutates the state and saves it. Any error, from the
    /// change itself or from its save, puts the whole state back as it was.
    pub(crate) fn transaction<T>(
        &mut self,
        change: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let previous = self.data.clone();
        let result = change(self);
        if result.is_err() {
            self.data = previous;
        }
        result
    }

    /// Run `change` on the workspace records and save. A failed save restores
    /// them, so memory never holds a binding or journal that disk does not.
    fn save_workspace_records(&mut self, change: impl FnOnce(&mut StateData)) -> Result<()> {
        let bindings = self.data.herdr_workspaces.clone();
        let intents = self.data.herdr_workspace_intents.clone();
        change(&mut self.data);
        let saved = self.save();
        if saved.is_err() {
            self.data.herdr_workspaces = bindings;
            self.data.herdr_workspace_intents = intents;
        }
        saved
    }

    /// Journal a create before Herdr is asked. Fails, creating nothing, if the
    /// journal cannot be made durable.
    pub fn journal_workspace_create(&mut self, intent: WorkspaceIntent) -> Result<()> {
        self.save_workspace_records(|data| {
            data.herdr_workspace_intents.retain(|i| i.key != intent.key);
            data.herdr_workspace_intents.push(intent);
        })
    }

    /// The create reply was lost: keep the entry so its marker can be matched.
    pub fn mark_workspace_outcome_unknown(&mut self, key: &WorkspaceKey) -> Result<()> {
        self.save_workspace_records(|data| {
            if let Some(i) = data
                .herdr_workspace_intents
                .iter_mut()
                .find(|i| &i.key == key)
            {
                i.outcome_unknown = true;
            }
        })
    }

    /// Herdr proved nothing was created.
    pub fn clear_workspace_intent(&mut self, key: &WorkspaceKey) -> Result<()> {
        self.save_workspace_records(|data| data.herdr_workspace_intents.retain(|i| &i.key != key))
    }

    /// Bind (or rebind) the key to a workspace and settle its journal entry in
    /// one durable write. A rebind of an existing key is a ledger event.
    pub fn bind_workspace(
        &mut self,
        key: &WorkspaceKey,
        workspace_id: &str,
        token: &str,
    ) -> Result<()> {
        self.save_workspace_records(|data| {
            data.herdr_workspace_intents.retain(|i| &i.key != key);
            let binding = WorkspaceBinding {
                key: key.clone(),
                workspace_id: workspace_id.into(),
                token: token.into(),
                created_ms: now_ms(),
            };
            match data.herdr_workspaces.iter_mut().find(|b| &b.key == key) {
                Some(existing) => *existing = binding,
                None => data.herdr_workspaces.push(binding),
            }
        })
    }

    /// Mutate a run and persist. The change is kept in memory even if the
    /// write fails, so the next successful save carries it.
    pub fn update_run(&mut self, id: &str, f: impl FnOnce(&mut Run)) -> Result<Run> {
        let r = self
            .data
            .runs
            .iter_mut()
            .find(|r| r.id == id)
            .with_context(|| format!("unknown run {id}"))?;
        f(r);
        // The refusal proof belongs to the Failed status it was recorded with.
        if r.status != RunStatus::Failed {
            r.start_refused_before_input = false;
        }
        let r = r.clone();
        self.save()?;
        Ok(r)
    }

    /// Claim the one pane-close attempt for a run whose Exit was verified.
    /// False when it was already attempted: it is never repeated.
    pub fn begin_exit_closure(&mut self, id: &str) -> Result<bool> {
        self.transaction(|this| {
            let run = this
                .data
                .runs
                .iter_mut()
                .find(|r| r.id == id)
                .context("unknown run")?;
            if run.exit_closure.is_some() || !run.closed_by_exit() {
                return Ok(false);
            }
            run.exit_closure = Some(ExitClosure {
                pane: PaneClose::Closing,
                detail: "Closing the pane after a verified Exit".into(),
                at_ms: now_ms(),
                archive_blocked: None,
            });
            this.save()?;
            Ok(true)
        })
    }
    /// Record how the closing steps ended. A verified Exit also ends an archived
    /// run's unverified mark: its process is gone.
    pub fn settle_exit_closure(
        &mut self,
        id: &str,
        pane: PaneClose,
        detail: &str,
        archive_blocked: Option<String>,
    ) -> Result<()> {
        self.transaction(|this| {
            let run = this
                .data
                .runs
                .iter_mut()
                .find(|r| r.id == id)
                .context("unknown run")?;
            run.exit_closure = Some(ExitClosure {
                pane,
                detail: detail.into(),
                at_ms: now_ms(),
                archive_blocked,
            });
            if pane == PaneClose::Closed && run.archived_ms.is_some() {
                this.data.unverified_archives.remove(id);
            }
            this.save()
        })
    }
    /// Archive changes only visibility; retain the whole run and all linked
    /// records. The caller (the hub) has already listed every warning and the
    /// owner confirmed it, so nothing here refuses. `overrides` records what was
    /// confirmed; a plain archive clears an earlier record and Restore keeps it.
    /// Open questions and approvals stay recorded on the run.
    pub fn set_run_archived(
        &mut self,
        id: &str,
        archived: bool,
        overrides: Option<ArchiveOverrides>,
    ) -> Result<Run> {
        let i = self
            .data
            .runs
            .iter()
            .position(|r| r.id == id)
            .context("unknown run")?;
        if !archived {
            self.data
                .ensure_active_workstream(&self.data.runs[i].workstream_id)?;
        }
        if self.data.runs[i].archived_ms.is_some() == archived {
            return Ok(self.data.runs[i].clone());
        }
        self.transaction(|this| {
            this.data.runs[i].archived_ms = archived.then(now_ms);
            this.data.runs[i].archive_cascade = None;
            if archived {
                match overrides {
                    Some(mark) => this.data.unverified_archives.insert(id.to_string(), mark),
                    None => this.data.unverified_archives.remove(id),
                };
            }
            this.save()?;
            Ok(this.data.runs[i].clone())
        })
    }

    /// A cleared conversation: archive `old_id` and adopt the pane's new
    /// conversation as a new run in the same workstream and kind, linked both
    /// ways, in one saved change. If the save fails neither change is kept.
    /// Open questions, approvals, claims and history stay on the archived run;
    /// no blocker applies because that conversation can never resume.
    pub fn replace_conversation(
        &mut self,
        old_id: &str,
        pane: &crate::herdr::Pane,
    ) -> Result<Replacement> {
        let old = self
            .data
            .runs
            .iter()
            .find(|r| r.id == old_id)
            .cloned()
            .context("unknown run")?;
        anyhow::ensure!(
            old.archived_ms.is_none() && old.exited_ms.is_none() && !self.data.superseded(&old),
            "run {old_id} is already closed or replaced"
        );
        self.transaction(|this| {
            let mut run = this.build_run(
                &old.workstream_id,
                &old.cli,
                pane.cwd.as_deref().unwrap_or(&old.cwd),
                &old.herdr_session,
                None,
            )?;
            run.agent_kind = old.agent_kind;
            run.status = RunStatus::Running;
            run.detail = "Adopted a cleared conversation".into();
            run.adopted = true;
            run.herdr_target = old.herdr_target.clone();
            run.pane_id = old.pane_id.clone();
            run.terminal_id = pane.terminal_id.clone().or_else(|| old.terminal_id.clone());
            run.agent_session = pane.agent_session.clone();
            run.replaces = Some(old.id.clone());
            // Keeps it a map-ticket run or the map's build commander. A ticket claim
            // is keyed on `source_request_id`, which stays on the archived run.
            if old.is_map_ticket_run()
                || matches!(
                    old.source_preview.as_ref().map(|p| &p.source),
                    Some(crate::planning::RunSource::Commander { .. })
                )
            {
                run.source_preview = old.source_preview.clone();
            }
            run.kind_number = this.allocate_kind_number(&run.workstream_id, run.agent_kind)?;
            let new_id = run.id.clone();
            let i = this
                .data
                .runs
                .iter()
                .position(|r| r.id == old_id)
                .context("unknown run")?;
            this.data.runs[i].archived_ms = Some(now_ms());
            this.data.runs[i].archive_cascade = None;
            this.data.runs[i].replaced_by = Some(new_id);
            this.data.runs[i].drop_blocker();
            this.data.unverified_archives.remove(old_id);
            this.data.runs.push(run.clone());
            this.save()?;
            Ok(Replacement {
                old: this.data.runs[i].clone(),
                new: run,
            })
        })
    }

    pub fn report_completion(&mut self, id: &str, message: &str, completed: bool) -> Result<Run> {
        self.report_completion_outcome(id, message, completed, None)
    }
    pub fn report_completion_outcome(
        &mut self,
        id: &str,
        message: &str,
        completed: bool,
        outcome: Option<CompletionOutcome>,
    ) -> Result<Run> {
        self.report_status_with_gate(id, message, completed, outcome, None, None)
    }
    /// A status report that may also carry the ticket gate. A refused gate refuses
    /// the whole report and writes nothing.
    pub fn report_status_with_gate(
        &mut self,
        id: &str,
        message: &str,
        completed: bool,
        outcome: Option<CompletionOutcome>,
        gate: Option<TicketGate>,
        parts: Option<Box<StatusParts>>,
    ) -> Result<Run> {
        let message = clean_text(message, "status", MAX_TEXT)?;
        let parts = StatusParts::cleaned(parts)?;
        if let Some(gate) = &gate {
            gate.validate()?;
            let run = self
                .data
                .runs
                .iter()
                .find(|r| r.id == id)
                .with_context(|| format!("unknown run {id}"))?;
            anyhow::ensure!(run.is_map_ticket_run(), TICKET_GATE_NOT_A_TICKET_RUN);
        }
        self.transaction(|this| {
            this.update_run(id, |r| {
                r.record_completion(message, completed, outcome, now_ms(), true, parts);
                if gate.is_some() {
                    r.ticket_gate = gate;
                }
            })
        })
    }

    /// Record the status an agent reported for `run_id`.
    pub fn report_status(&mut self, run_id: &str, message: &str) -> Result<Run> {
        self.report_completion(run_id, message, false)
    }

    /// Save a new question from `run_id`. A run that never started cannot ask.
    pub fn ask_question(
        &mut self,
        run_id: &str,
        text: &str,
        choices: &[String],
    ) -> Result<Question> {
        let run = self
            .data
            .runs
            .iter()
            .find(|r| r.id == run_id)
            .with_context(|| format!("unknown run {run_id}"))?;
        anyhow::ensure!(
            run.archived_ms.is_none(),
            "Restore the archived run before asking questions"
        );
        self.data.ensure_active_workstream(&run.workstream_id)?;
        if matches!(run.status, RunStatus::Failed) {
            bail!("run {run_id} did not start, so it cannot ask questions");
        }
        let text = clean_text(text, "question", MAX_TEXT)?;
        if choices.len() > MAX_CHOICES {
            bail!("a question can offer at most {MAX_CHOICES} choices");
        }
        let choices = choices
            .iter()
            .map(|c| clean_text(c, "choice", MAX_NAME))
            .collect::<Result<Vec<_>>>()?;
        let q = Question {
            batch_id: None,
            recommendation: None,
            note: None,
            shared_note: None,
            id: format!("q_{}", crate::random_hex(6)),
            run_id: run_id.to_string(),
            text,
            choices,
            status: QuestionStatus::Waiting,
            answer: None,
            asked_ms: now_ms(),
            answered_ms: None,
            wake_outcome: None,
            wake_wait: None,
        };
        self.data.questions.push(q.clone());
        if let Err(e) = self.save() {
            self.data.questions.pop();
            return Err(e);
        }
        Ok(q)
    }

    pub fn question_batch(&self, run_id: &str, batch_id: &str) -> Result<QuestionBatchView> {
        let batch = self
            .data
            .question_batches
            .iter()
            .find(|b| b.id == batch_id && b.run_id == run_id)
            .context("unknown batch for this run")?
            .clone();
        let questions = batch
            .question_ids
            .iter()
            .map(|id| self.question(id).cloned().context("batch question missing"))
            .collect::<Result<Vec<_>>>()?;
        Ok(QuestionBatchView { batch, questions })
    }
    pub fn ask_question_batch(
        &mut self,
        run_id: &str,
        request_id: &str,
        input: Vec<BatchQuestionInput>,
    ) -> Result<QuestionBatchView> {
        request_identity(request_id)?;
        if let Some(batch) = self
            .data
            .question_batches
            .iter()
            .find(|b| b.run_id == run_id && b.request_id == request_id)
        {
            anyhow::ensure!(
                batch.input == input,
                "batch request ID already belongs to another payload"
            );
            return self.question_batch(run_id, &batch.id);
        }
        let run = self
            .data
            .runs
            .iter()
            .find(|r| r.id == run_id)
            .context("unknown run")?;
        anyhow::ensure!(
            run.archived_ms.is_none() && run.status != RunStatus::Failed,
            "run cannot ask questions"
        );
        self.data.ensure_active_workstream(&run.workstream_id)?;
        let view = new_question_batch(run_id, request_id, input)?;
        self.transaction(|this| {
            this.data.questions.extend(view.questions.clone());
            this.data.question_batches.push(view.batch.clone());
            this.save()?;
            Ok(view)
        })
    }
    /// Record each answer on its question and bump the batch version. A
    /// question missing from the state is an error, so the enclosing
    /// transaction restores whatever earlier answers already changed.
    fn apply_batch_answers(&mut self, index: usize, submission: &BatchSubmission) -> Result<()> {
        for answer in &submission.answers {
            let q = self
                .data
                .questions
                .iter_mut()
                .find(|q| q.id == answer.question_id)
                .with_context(|| format!("missing question {}", answer.question_id))?;
            q.status = QuestionStatus::AnswerSaved;
            q.answer = Some(answer.answer.clone());
            q.note = answer.note.clone();
            q.shared_note = submission.shared_note.clone();
            q.answered_ms = Some(now_ms());
        }
        self.data.question_batches[index].version += 1;
        Ok(())
    }

    /// Validate every answer against the version the owner reviewed, then save once.
    /// A receipt retry returns current state; altered retries and stale edits are refused.
    pub fn answer_question_batch(
        &mut self,
        batch_id: &str,
        submission: BatchSubmission,
    ) -> Result<QuestionBatchView> {
        request_identity(&submission.request_id)?;
        let index = self
            .data
            .question_batches
            .iter()
            .position(|b| b.id == batch_id)
            .context("unknown batch")?;
        let batch = &self.data.question_batches[index];
        if let Some(previous) = batch
            .submissions
            .iter()
            .find(|s| s.request_id == submission.request_id)
        {
            anyhow::ensure!(
                previous == &submission,
                "answer request ID already belongs to another payload"
            );
            return self.question_batch(&batch.run_id, batch_id);
        }
        anyhow::ensure!(
            !submission.answers.iter().any(|answer| {
                batch.question_ids.contains(&answer.question_id)
                    && self
                        .question(&answer.question_id)
                        .is_some_and(|q| q.status == QuestionStatus::Withdrawn)
            }),
            "the agent withdrew a question you answered; nothing was saved"
        );
        anyhow::ensure!(
            submission.version == batch.version,
            "batch changed; refresh and review before submitting"
        );
        anyhow::ensure!(
            !submission.answers.is_empty() && submission.answers.len() <= batch.question_ids.len(),
            "submit at least one answered question"
        );
        let mut ids = std::collections::BTreeSet::new();
        for answer in &submission.answers {
            anyhow::ensure!(
                ids.insert(&answer.question_id) && batch.question_ids.contains(&answer.question_id),
                "duplicate or unrelated question"
            );
            let q = self
                .question(&answer.question_id)
                .context("missing question")?;
            anyhow::ensure!(
                q.status == QuestionStatus::Waiting,
                "question already answered"
            );
            let cleaned = clean_text(&answer.answer, "answer", MAX_TEXT)?;
            anyhow::ensure!(
                cleaned == answer.answer,
                "answer must not have surrounding whitespace"
            );
            if let Some(note) = &answer.note {
                batch_text(note, "note", MAX_TEXT)?;
            }
        }
        if let Some(note) = &submission.shared_note {
            batch_text(note, "shared note", MAX_TEXT)?;
        }
        let run_id = batch.run_id.clone();
        self.transaction(|this| {
            this.apply_batch_answers(index, &submission)?;
            this.data.question_batches[index]
                .submissions
                .push(submission);
            this.save()
        })?;
        self.question_batch(&run_id, batch_id)
    }

    /// Initial intent is transactional: a failed save means no input may be
    /// sent, and later saves must not invent an attempt that never occurred.
    /// Persist acknowledgment of the currently displayed uncertain inputs.
    pub fn acknowledge_uncertain_inputs(&mut self, id: &str, expected: &[String]) -> Result<Run> {
        let index = self
            .data
            .runs
            .iter()
            .position(|run| run.id == id)
            .context("unknown run")?;
        let run = &mut self.data.runs[index];
        let ids: std::collections::BTreeSet<_> = expected.iter().cloned().collect();
        anyhow::ensure!(
            !ids.is_empty()
                && ids.len() <= 2
                && ids.len() == expected.len()
                && ids == run.uncertain_input_ids(),
            "uncertain input changed; refresh and inspect the current request before acknowledging"
        );
        if run.delivery_acknowledgements == ids {
            return Ok(run.clone());
        }
        let previous = std::mem::replace(&mut run.delivery_acknowledgements, ids);
        if let Err(error) = self.save() {
            self.data.runs[index].delivery_acknowledgements = previous;
            return Err(error);
        }
        Ok(self.data.runs[index].clone())
    }

    /// Initial intent is transactional: a failed save means no input may be
    /// sent, and later saves must not invent an attempt that never occurred.
    pub fn begin_trust_decision(&mut self, id: &str, request_id: &str, allow: bool) -> Result<Run> {
        let index = self
            .data
            .runs
            .iter()
            .position(|r| r.id == id)
            .context("unknown run")?;
        anyhow::ensure!(
            self.data.runs[index].archived_ms.is_none(),
            "Restore this archived run before executing input"
        );
        let run = &self.data.runs[index];
        anyhow::ensure!(
            run.status == RunStatus::Launching
                && run.awaiting_owner.as_deref() == Some("trust_folder")
                && run.cli == "claude",
            "the trust request expired or is unavailable; open the pane"
        );
        let previous = self.data.runs[index].trust_decision.clone();
        anyhow::ensure!(previous.is_none(), "trust decision already recorded");
        self.data.runs[index].trust_decision = Some(TrustDecision {
            request_id: request_id.into(),
            allow,
            outcome: InputOutcome::Sending,
        });
        if let Err(e) = self.save() {
            self.data.runs[index].trust_decision = previous;
            return Err(e);
        }
        Ok(self.data.runs[index].clone())
    }

    /// Say on the run's unwoken saved answers why their wake is held, or with
    /// `None` that nothing known holds it. A failed save keeps the note in
    /// memory for the next one.
    pub fn note_wake_wait(&mut self, run_id: &str, reason: Option<&str>) {
        let mut changed = false;
        for question in self.data.questions.iter_mut().filter(|q| {
            q.run_id == run_id
                && q.status == QuestionStatus::AnswerSaved
                && q.wake_outcome.is_none()
                && q.wake_wait.as_deref() != reason
                && q.wake_wait.as_deref() != Some(HELD_FOR_OLD_SPOKE)
        }) {
            question.wake_wait = reason.map(str::to_owned);
            changed = true;
        }
        if !changed {
            return;
        }
        if let Err(error) = self.save() {
            eprintln!("could not save why a wake is waiting: {error:#}");
        }
    }

    /// Mark, or unmark, saved answers as waiting for a spoke upgrade.
    pub(crate) fn hold_for_old_spoke(&mut self, ids: &[String], held: bool) {
        let mut changed = false;
        for question in self.data.questions.iter_mut().filter(|q| {
            ids.contains(&q.id) && (q.wake_wait.as_deref() == Some(HELD_FOR_OLD_SPOKE)) != held
        }) {
            question.wake_wait = held.then(|| HELD_FOR_OLD_SPOKE.to_owned());
            changed = true;
        }
        if !changed {
            return;
        }
        if let Err(error) = self.save() {
            eprintln!("could not save why an answer is held: {error:#}");
        }
    }

    pub fn set_wake_outcome(&mut self, id: &str, outcome: InputOutcome) -> Result<()> {
        self.set_wake_outcome_at(id, outcome, now_ms())
    }

    /// Record how a saved-answer wake went. Sending, Submitted and
    /// DeliveryUnknown all mean input may have reached the pane (a send that
    /// returned an error may still have typed), so each stamps the run's
    /// marker at the moment the outcome is recorded, after the send returned.
    ///
    /// A failed save treats the two kinds differently. The `Sending` claim is
    /// recorded before anything is typed, so it rolls back and the wake skips.
    /// `Submitted` and `DeliveryUnknown` are recorded after the send returned:
    /// the text is already in the pane, so rolling back to `Sending` would hold
    /// the run until a restart. They stay in memory, stamp the marker and the
    /// error is returned for the caller to log; disk still holds `Sending`,
    /// which startup converts to `DeliveryUnknown`, and the next successful
    /// save persists the outcome.
    pub fn set_wake_outcome_at(&mut self, id: &str, outcome: InputOutcome, at: u64) -> Result<()> {
        let index = self
            .data
            .questions
            .iter()
            .position(|q| q.id == id)
            .context("unknown question")?;
        let previous = self.data.questions[index].wake_outcome;
        self.data.questions[index].wake_outcome = Some(outcome);
        self.data.questions[index].wake_wait = None;
        let saved = self.save();
        if saved.is_err() && outcome == InputOutcome::Sending {
            self.data.questions[index].wake_outcome = previous;
            return saved;
        }
        if matches!(
            outcome,
            InputOutcome::Sending | InputOutcome::Submitted | InputOutcome::DeliveryUnknown
        ) {
            let run_id = self.data.questions[index].run_id.clone();
            self.wake_typed_ms.insert(run_id, at);
        }
        self.wake_typed_ms
            .retain(|_, typed| at.saturating_sub(*typed) < DELIVERY_SETTLE_MS);
        saved
    }

    pub fn question(&self, id: &str) -> Option<&Question> {
        self.data.questions.iter().find(|q| q.id == id)
    }

    /// Save the owner's answer. Repeating a submission returns the question
    /// as it stands, with the first answer kept. Reject a late answer to a
    /// question dismissed while still waiting.
    pub fn answer_question(&mut self, id: &str, answer: &str) -> Result<Question> {
        let q = self
            .question(id)
            .with_context(|| format!("unknown question {id}"))?;
        if q.status == QuestionStatus::Dismissed && q.answer.is_none() {
            bail!("question was dismissed; answer not saved");
        }
        if q.status == QuestionStatus::Withdrawn {
            bail!("the agent withdrew this question; answer not saved");
        }
        anyhow::ensure!(
            q.batch_id.is_none(),
            "answer this question through its reviewed batch"
        );
        if q.status != QuestionStatus::Waiting {
            return Ok(q.clone());
        }
        let answer = clean_text(answer, "answer", MAX_TEXT)?;
        let previous = q.clone();
        let q = self.data.questions.iter_mut().find(|q| q.id == id).unwrap();
        q.status = QuestionStatus::AnswerSaved;
        q.answer = Some(answer);
        q.answered_ms = Some(now_ms());
        let q = q.clone();
        if let Err(e) = self.save() {
            *self.data.questions.iter_mut().find(|q| q.id == id).unwrap() = previous;
            return Err(e);
        }
        Ok(q)
    }

    pub fn dismiss_question(&mut self, id: &str) -> Result<Question> {
        let index = self
            .data
            .questions
            .iter()
            .position(|q| q.id == id)
            .context("unknown question")?;
        let previous = self.data.questions[index].clone();
        if previous.status.is_abandoned() {
            return Ok(previous);
        }
        anyhow::ensure!(previous.status.is_open(), "question was already delivered");
        self.data.questions[index].status = QuestionStatus::Dismissed;
        if let Err(error) = self.save() {
            self.data.questions[index] = previous;
            return Err(error);
        }
        Ok(self.data.questions[index].clone())
    }

    /// Close every open question of one batch together, retaining text and saved
    /// answers. The caller proves verified terminal absence first. One save: a
    /// failure restores the whole previous state, never half a batch.
    pub fn dismiss_question_batch(&mut self, batch_id: &str) -> Result<QuestionBatchView> {
        let index = self
            .data
            .question_batches
            .iter()
            .position(|b| b.id == batch_id)
            .context("unknown batch")?;
        let run_id = self.data.question_batches[index].run_id.clone();
        let ids = self.data.question_batches[index].question_ids.clone();
        let open: Vec<_> = ids
            .iter()
            .filter(|id| self.question(id).is_some_and(|q| q.status.is_open()))
            .cloned()
            .collect();
        if open.is_empty() {
            anyhow::ensure!(
                ids.iter()
                    .any(|id| self.question(id).is_some_and(|q| q.status.is_abandoned())),
                "batch has no open question"
            );
            return self.question_batch(&run_id, batch_id);
        }
        self.transaction(|this| {
            for question in &mut this.data.questions {
                if open.contains(&question.id) {
                    question.status = QuestionStatus::Dismissed;
                }
            }
            // A reviewed draft for the old version must be reviewed again.
            this.data.question_batches[index].version += 1;
            this.save()
        })?;
        self.question_batch(&run_id, batch_id)
    }

    /// Withdraw what `run_id` asked and still waits on, keeping the text.
    /// Returns every targeted question as it now stands, so a saved answer
    /// reaches the agent instead of being discarded.
    pub fn withdraw_questions(
        &mut self,
        run_id: &str,
        target: &WithdrawTarget,
    ) -> Result<Vec<Question>> {
        let ids = match target {
            WithdrawTarget::Question(id) => {
                anyhow::ensure!(
                    self.question(id).is_some_and(|q| q.run_id == run_id),
                    "run {run_id} has no question {id}"
                );
                vec![id.clone()]
            }
            WithdrawTarget::Batch(id) => {
                self.question_batch(run_id, id)?.batch.question_ids.clone()
            }
        };
        let waiting: Vec<_> = ids
            .iter()
            .filter(|id| {
                self.question(id)
                    .is_some_and(|q| q.status == QuestionStatus::Waiting)
            })
            .cloned()
            .collect();
        if !waiting.is_empty() {
            self.transaction(|this| {
                for question in &mut this.data.questions {
                    if waiting.contains(&question.id) {
                        question.status = QuestionStatus::Withdrawn;
                    }
                }
                for batch in &mut this.data.question_batches {
                    // A reviewed draft for the old version must be reviewed again.
                    if batch.question_ids.iter().any(|id| waiting.contains(id)) {
                        batch.version += 1;
                    }
                }
                this.save()
            })?;
        }
        Ok(ids
            .iter()
            .filter_map(|id| self.question(id).cloned())
            .collect())
    }

    /// Mark a saved answer delivered once the agent's tool call has returned it.
    pub fn confirm_delivery(&mut self, id: &str) -> Result<Question> {
        let q = self
            .data
            .questions
            .iter_mut()
            .find(|q| q.id == id)
            .with_context(|| format!("unknown question {id}"))?;
        if q.status == QuestionStatus::AnswerSaved {
            let previous = q.clone();
            q.status = QuestionStatus::Delivered;
            let q = q.clone();
            if let Err(e) = self.save() {
                *self.data.questions.iter_mut().find(|q| q.id == id).unwrap() = previous;
                return Err(e);
            }
            return Ok(q);
        }
        Ok(q.clone())
    }

    pub fn set_project_priority(&mut self, id: &str, priority: Priority) -> Result<Project> {
        let p = self
            .data
            .projects
            .iter_mut()
            .find(|p| p.id == id)
            .with_context(|| format!("unknown project {id}"))?;
        let previous = p.priority;
        p.priority = priority;
        let project = p.clone();
        if let Err(e) = self.save() {
            self.data
                .projects
                .iter_mut()
                .find(|p| p.id == id)
                .unwrap()
                .priority = previous;
            return Err(e);
        }
        Ok(project)
    }

    pub fn set_workstream_priority(&mut self, id: &str, priority: Priority) -> Result<Workstream> {
        let w = self
            .data
            .workstreams
            .iter_mut()
            .find(|w| w.id == id)
            .with_context(|| format!("unknown workstream {id}"))?;
        let previous = w.priority;
        w.priority = priority;
        let workstream = w.clone();
        if let Err(e) = self.save() {
            self.data
                .workstreams
                .iter_mut()
                .find(|w| w.id == id)
                .unwrap()
                .priority = previous;
            return Err(e);
        }
        Ok(workstream)
    }

    /// Swap with the nearest neighbour in the same priority bucket. A project
    /// at the edge, or an archived one (which holds no rank), is left as is.
    pub fn move_project(&mut self, id: &str, direction: Direction) -> Result<Project> {
        let index = self
            .data
            .projects
            .iter()
            .position(|p| p.id == id)
            .with_context(|| format!("unknown project {id}"))?;
        let project = &self.data.projects[index];
        let mut at = index;
        if project.archive.is_none() {
            let neighbour = neighbour_index(&self.data.projects, index, direction, |p| {
                p.archive.is_none() && p.priority == project.priority
            });
            if let Some(other) = neighbour {
                self.data.projects.swap(index, other);
                if let Err(e) = self.save() {
                    self.data.projects.swap(index, other);
                    return Err(e);
                }
                at = other;
            }
        }
        Ok(self.data.projects[at].clone())
    }

    /// As [`Store::move_project`], within one project's workstreams.
    pub fn move_workstream(&mut self, id: &str, direction: Direction) -> Result<Workstream> {
        let index = self
            .data
            .workstreams
            .iter()
            .position(|w| w.id == id)
            .with_context(|| format!("unknown workstream {id}"))?;
        let workstream = &self.data.workstreams[index];
        let mut at = index;
        if workstream.archive.is_none() {
            let neighbour = neighbour_index(&self.data.workstreams, index, direction, |w| {
                w.archive.is_none()
                    && w.project_id == workstream.project_id
                    && w.priority == workstream.priority
            });
            if let Some(other) = neighbour {
                self.data.workstreams.swap(index, other);
                if let Err(e) = self.save() {
                    self.data.workstreams.swap(index, other);
                    return Err(e);
                }
                at = other;
            }
        }
        Ok(self.data.workstreams[at].clone())
    }

    /// Projects by priority, then stored position: the rank order.
    pub fn ranked_projects(&self) -> Vec<Project> {
        let mut projects = self.data.projects.clone();
        projects.sort_by_key(|p| p.priority);
        projects
    }

    /// Workstreams by priority, then stored position: the rank order.
    pub fn ranked_workstreams(&self) -> Vec<Workstream> {
        let mut workstreams = self.data.workstreams.clone();
        workstreams.sort_by_key(|w| w.priority);
        workstreams
    }

    /// The first workflow prompt is input, so its intent must be durable before sending.
    pub fn begin_launch_prompt(&mut self, id: &str, observed: Option<String>) -> Result<bool> {
        let index = self
            .data
            .runs
            .iter()
            .position(|r| r.id == id)
            .context("unknown run")?;
        let previous = self.data.runs[index].clone();
        let run = &mut self.data.runs[index];
        if run.archived_ms.is_some()
            || run.status != RunStatus::Running
            || run
                .launch
                .as_ref()
                .is_none_or(|l| l.final_prompt.is_empty())
            || run.launch_prompt_outcome.is_some()
        {
            return Ok(false);
        }
        if !run.pin_session(observed) {
            bail!("agent conversation changed before initial prompt");
        }
        run.launch_prompt_outcome = Some(InputOutcome::Sending);
        // This namespace owns current/legacy readiness failures and errors
        // from failed intent saves. None still means unsent; once Sending is
        // durable, none of those diagnostics may claim the task was not sent.
        if run.detail.starts_with(PROMPT_UNSENT) {
            run.detail = "Initial task submission recorded; see its delivery status.".into();
        }
        if let Err(e) = self.save() {
            self.data.runs[index] = previous;
            return Err(e);
        }
        Ok(true)
    }

    pub fn configure_project(
        &mut self,
        id: &str,
        default_host: Option<String>,
        checkouts: std::collections::BTreeMap<String, String>,
    ) -> Result<Project> {
        validate_execution(default_host.as_deref(), &checkouts)?;
        let i = self
            .data
            .projects
            .iter()
            .position(|p| p.id == id)
            .context("unknown project")?;
        let old = self.data.projects[i].clone();
        self.data.projects[i].default_host = default_host;
        self.data.projects[i].checkouts = checkouts;
        if let Err(e) = self.save() {
            self.data.projects[i] = old;
            return Err(e);
        }
        Ok(self.data.projects[i].clone())
    }

    pub fn save_workflow(
        &mut self,
        project_id: &str,
        id: Option<&str>,
        mut fields: crate::workflow::WorkflowFields,
    ) -> Result<crate::workflow::Workflow> {
        if !self.data.projects.iter().any(|p| p.id == project_id) {
            bail!("unknown project");
        }
        crate::workflow::validate_fields(&fields)?;
        fields.name = fields.name.trim().into();
        let old = self.data.workflows.clone();
        let workflow = if let Some(id) = id {
            let w = self
                .data
                .workflows
                .iter_mut()
                .find(|w| w.id == id && w.project_id == project_id)
                .context("unknown workflow in this project")?;
            w.revision = w
                .revision
                .checked_add(1)
                .context("workflow revision exhausted")?;
            w.fields = fields;
            w.clone()
        } else {
            let w = crate::workflow::Workflow {
                id: format!("workflow_{}", crate::random_hex(6)),
                project_id: project_id.into(),
                revision: 1,
                fields,
            };
            self.data.workflows.push(w.clone());
            w
        };
        if let Err(e) = self.save() {
            self.data.workflows = old;
            return Err(e);
        }
        Ok(workflow)
    }

    fn project_slugs(&self, except: Option<&str>) -> std::collections::BTreeSet<String> {
        self.data
            .project_slug_tombstones
            .iter()
            .cloned()
            .chain(
                self.data
                    .projects
                    .iter()
                    .filter(|p| Some(p.id.as_str()) != except)
                    .map(|p| p.slug.clone()),
            )
            .collect()
    }

    fn workstream_slugs(
        &self,
        project: &str,
        except: Option<&str>,
    ) -> std::collections::BTreeSet<String> {
        self.data
            .workstream_slug_tombstones
            .get(project)
            .into_iter()
            .flatten()
            .cloned()
            .chain(
                self.data
                    .workstreams
                    .iter()
                    .filter(|w| w.project_id == project && Some(w.id.as_str()) != except)
                    .map(|w| w.slug.clone()),
            )
            .collect()
    }

    fn migrate_slugs(&mut self) -> bool {
        // 0.1.0 appended records in creation order but stored no timestamp.
        // Zero is the serde default for those records, not proof of a tie.
        // Preserve their insertion order; only recorded timestamps use ID ties.
        let mut projects: Vec<_> = self
            .data
            .projects
            .iter()
            .enumerate()
            .filter(|(_, p)| p.slug.is_empty())
            .map(|(index, p)| {
                (
                    p.created_ms,
                    if p.created_ms == 0 { index } else { 0 },
                    p.id.clone(),
                )
            })
            .collect();
        projects.sort();
        let mut changed = false;
        for (_, _, id) in projects {
            let i = self.data.projects.iter().position(|p| p.id == id).unwrap();
            self.data.projects[i].slug = allocate_slug(
                &self.data.projects[i].name,
                "project",
                None,
                &self.project_slugs(None),
            )
            .expect("generated slug");
            changed = true;
        }
        let mut streams: Vec<_> = self
            .data
            .workstreams
            .iter()
            .enumerate()
            .filter(|(_, w)| w.slug.is_empty())
            .map(|(index, w)| {
                (
                    w.created_ms,
                    if w.created_ms == 0 { index } else { 0 },
                    w.id.clone(),
                )
            })
            .collect();
        streams.sort();
        for (_, _, id) in streams {
            let i = self
                .data
                .workstreams
                .iter()
                .position(|w| w.id == id)
                .unwrap();
            let w = &self.data.workstreams[i];
            self.data.workstreams[i].slug = allocate_slug(
                &w.name,
                "workstream",
                None,
                &self.workstream_slugs(&w.project_id, None),
            )
            .expect("generated slug");
            changed = true;
        }
        changed
    }

    pub fn edit_project(&mut self, id: &str, name: &str, slug: &str) -> Result<Project> {
        let name = clean_name(name, "project")?;
        let slug = allocate_slug(&name, "project", Some(slug), &self.project_slugs(Some(id)))?;
        let i = self
            .data
            .projects
            .iter()
            .position(|p| p.id == id)
            .context("unknown project")?;
        let old = self.data.projects[i].clone();
        self.data.projects[i].name = name;
        self.data.projects[i].slug = slug;
        if let Err(e) = self.save() {
            self.data.projects[i] = old;
            return Err(e);
        }
        Ok(self.data.projects[i].clone())
    }

    pub fn edit_workstream(&mut self, id: &str, name: &str, slug: &str) -> Result<Workstream> {
        let name = clean_name(name, "workstream")?;
        let i = self
            .data
            .workstreams
            .iter()
            .position(|w| w.id == id)
            .context("unknown workstream")?;
        let slug = allocate_slug(
            &name,
            "workstream",
            Some(slug),
            &self.workstream_slugs(&self.data.workstreams[i].project_id, Some(id)),
        )?;
        let old = self.data.workstreams[i].clone();
        self.data.workstreams[i].name = name;
        self.data.workstreams[i].slug = slug;
        if let Err(e) = self.save() {
            self.data.workstreams[i] = old;
            return Err(e);
        }
        Ok(self.data.workstreams[i].clone())
    }

    /// Exact project slug lookup. Names and old slugs are never aliases.
    pub fn resolve_project(&self, slug: &str) -> Result<&Project> {
        let matches: Vec<_> = self
            .data
            .projects
            .iter()
            .filter(|p| p.slug == slug)
            .collect();
        anyhow::ensure!(
            matches.len() == 1,
            "unknown or ambiguous project slug '{slug}'"
        );
        Ok(matches[0])
    }

    pub fn resolve_workstream(&self, reference: &str) -> Result<&Workstream> {
        let (project, slug) = reference
            .split_once('/')
            .context("use project-slug/workstream-slug")?;
        let project = self.resolve_project(project)?;
        let matches: Vec<_> = self
            .data
            .workstreams
            .iter()
            .filter(|w| w.project_id == project.id && w.slug == slug)
            .collect();
        anyhow::ensure!(
            matches.len() == 1,
            "unknown or ambiguous workstream reference '{reference}'"
        );
        Ok(matches[0])
    }

    pub fn create_project(&mut self, name: &str) -> Result<Project> {
        self.create_project_with_slug(name, None)
    }

    pub fn create_project_with_slug(&mut self, name: &str, slug: Option<&str>) -> Result<Project> {
        self.create_project_with_setup(name, slug, ProjectSetup::default())
    }

    /// Create a project with its priority and execution settings in one save,
    /// so a refused setting leaves no half-configured project behind.
    pub fn create_project_with_setup(
        &mut self,
        name: &str,
        slug: Option<&str>,
        setup: ProjectSetup,
    ) -> Result<Project> {
        validate_execution(setup.default_host.as_deref(), &setup.checkouts)?;
        let name = clean_name(name, "project")?;
        let slug = allocate_slug(&name, "project", slug, &self.project_slugs(None))?;
        let p = Project {
            archive: None,
            default_host: setup.default_host,
            checkouts: setup.checkouts,
            id: format!("prj_{}", crate::random_hex(6)),
            name,
            slug,
            created_ms: now_ms(),
            priority: setup.priority,
        };
        self.data.projects.push(p.clone());
        if let Err(e) = self.save() {
            self.data.projects.pop();
            return Err(e);
        }
        Ok(p)
    }

    pub fn create_workstream(&mut self, project_id: &str, name: &str) -> Result<Workstream> {
        self.create_workstream_with_slug(project_id, name, None)
    }

    pub fn create_workstream_with_slug(
        &mut self,
        project_id: &str,
        name: &str,
        slug: Option<&str>,
    ) -> Result<Workstream> {
        let name = clean_name(name, "workstream")?;
        let slug = allocate_slug(
            &name,
            "workstream",
            slug,
            &self.workstream_slugs(project_id, None),
        )?;
        self.data.ensure_active_project(project_id)?;
        let w = Workstream {
            archive: None,
            id: format!("ws_{}", crate::random_hex(6)),
            project_id: project_id.to_string(),
            name,
            slug,
            created_ms: now_ms(),
            priority: Priority::default(),
        };
        self.data.workstreams.push(w.clone());
        if let Err(e) = self.save() {
            self.data.workstreams.pop();
            return Err(e);
        }
        Ok(w)
    }
}

pub(crate) fn now_ms() -> u64 {
    #[cfg(test)]
    if let Some(now) = test_clock::read_ms() {
        return now;
    }
    system_now_ms()
}

fn system_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A clock that moves one millisecond per read, so a test's delivery windows
/// stay open however long the machine takes, while later events still carry
/// later times (delivery proof needs that). Per thread: `#[tokio::test]` runs
/// the hub on the test's own thread, and other tests keep the real clock.
#[cfg(test)]
pub(crate) mod test_clock {
    use std::cell::Cell;
    use std::marker::PhantomData;

    thread_local! {
        static STEPPED_MS: Cell<Option<u64>> = const { Cell::new(None) };
    }

    pub(super) fn read_ms() -> Option<u64> {
        let now = STEPPED_MS.get()? + 1;
        STEPPED_MS.set(Some(now));
        Some(now)
    }

    /// Steps this thread's clock until dropped.
    pub(crate) struct SteppedClock(PhantomData<*const ()>);

    impl SteppedClock {
        pub(crate) fn start() -> Self {
            STEPPED_MS.set(Some(super::system_now_ms()));
            Self(PhantomData)
        }
    }

    impl Drop for SteppedClock {
        fn drop(&mut self) {
            STEPPED_MS.set(None);
        }
    }
}

pub fn state_path(dir: &Path) -> PathBuf {
    dir.join("state.json")
}

/// Lock file names inside a state directory.
pub const HUB_LOCK: &str = "hub.lock";
pub const OPEN_LOCK: &str = "open.lock";
pub const SPOKE_LOCK: &str = "spoke.lock";

pub fn socket_path(dir: &Path) -> PathBuf {
    dir.join("hub.sock")
}

pub fn auth_token_path(dir: &Path) -> PathBuf {
    dir.join("auth-token")
}

pub fn login_control_path(dir: &Path) -> PathBuf {
    dir.join("login-control.json")
}

impl Store {
    pub(crate) fn checkpoint_remote_sync(
        &mut self,
        binding: &str,
        next: Option<u64>,
        receipts: &[String],
    ) -> Result<()> {
        if self
            .data
            .remote_sync_cursors
            .get(binding)
            .copied()
            .unwrap_or(0)
            == next.unwrap_or(0)
            && receipts.iter().all(|id| {
                self.data
                    .remote_answer_receipts
                    .contains(&format!("{binding}:{id}"))
            })
        {
            return Ok(());
        }
        self.transaction(|this| {
            this.data
                .remote_sync_cursors
                .insert(binding.into(), next.unwrap_or(0));
            this.data
                .remote_answer_receipts
                .extend(receipts.iter().map(|id| format!("{binding}:{id}")));
            this.save()
        })
    }
    pub(crate) fn remote_event_seen(&self, spoke: &str, id: &str) -> bool {
        self.data
            .remote_event_ids
            .contains(&format!("{spoke}:{id}"))
    }
    pub(crate) fn validate_remote_run(
        &self,
        host: &str,
        spoke: &str,
        session: &str,
        run_id: &str,
    ) -> Result<usize> {
        let index = self
            .data
            .runs
            .iter()
            .position(|r| r.id == run_id)
            .context("remote event refers to an unknown run")?;
        let run = &self.data.runs[index];
        anyhow::ensure!(
            run.host == host
                && run.spoke_id.as_deref() == Some(spoke)
                && run.herdr_session == session,
            "remote event does not belong to this execution host"
        );
        Ok(index)
    }
    pub(crate) fn apply_remote_event(
        &mut self,
        host: &str,
        spoke: &str,
        session: &str,
        event: &crate::remote_mcp::RemoteEvent,
    ) -> Result<()> {
        anyhow::ensure!(
            !self.data.retired_runs.contains_key(&event.run_id),
            "Run capability retired; deleted records reject delayed reports"
        );
        if self.remote_event_seen(spoke, &event.id) {
            return Ok(());
        }
        let index = self.validate_remote_run(host, spoke, session, &event.run_id)?;
        self.transaction(|this| this.apply_remote_event_unchecked(spoke, index, event))
    }

    /// The mutation of `apply_remote_event` once the event is known to be new
    /// and to belong to the run at `index`.
    fn apply_remote_event_unchecked(
        &mut self,
        spoke: &str,
        index: usize,
        event: &crate::remote_mcp::RemoteEvent,
    ) -> Result<()> {
        if let Some(instance) = &event.instance {
            let run = &mut self.data.runs[index];
            anyhow::ensure!(
                run.pane_id.as_deref() == Some(instance.pane_id.as_str())
                    && run.terminal_id.as_deref() == Some(instance.terminal_id.as_str()),
                "remote event instance changed"
            );
            anyhow::ensure!(
                run.pin_session(instance.agent_session.clone()),
                "remote conversation changed"
            );
        }
        use crate::remote_mcp::RemotePayload;
        match &event.payload {
            RemotePayload::Status {
                message,
                completed,
                completion_outcome,
                ticket_gate,
                parts,
            } => {
                let text = clean_text(message, "status", MAX_TEXT)?;
                let run = &mut self.data.runs[index];
                let verified = event
                    .instance
                    .as_ref()
                    .is_some_and(|instance| instance.agent_session.is_some());
                // An unseen delayed status must not revive success after newer progress.
                if event.emitted_ms >= run.completion_phase_started_ms()
                    && run.reported_ms.is_none_or(|at| event.emitted_ms >= at)
                {
                    run.record_completion(
                        text,
                        *completed,
                        *completion_outcome,
                        event.emitted_ms,
                        verified,
                        // Invalid parts from a spoke are dropped, not the status.
                        StatusParts::cleaned(parts.clone()).unwrap_or_default(),
                    );
                    // A spoke cannot tell a ticket run from another, so the hub keeps
                    // the status and drops a gate that does not apply.
                    if let Some(gate) = ticket_gate.filter(|g| g.validate().is_ok()) {
                        if run.is_map_ticket_run() {
                            run.ticket_gate = Some(gate);
                        }
                    }
                }
            }
            RemotePayload::Question { question: q } => {
                anyhow::ensure!(
                    q.run_id == event.run_id
                        && q.id.starts_with("q_")
                        && q.id.len() <= 80
                        && q.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                    "invalid remote question identity"
                );
                anyhow::ensure!(
                    q.batch_id.is_none()
                        && q.recommendation.is_none()
                        && q.note.is_none()
                        && q.shared_note.is_none()
                        && q.status == QuestionStatus::Waiting
                        && q.answer.is_none()
                        && q.choices.len() <= MAX_CHOICES,
                    "invalid remote question state"
                );
                clean_text(&q.text, "question", MAX_TEXT)?;
                for c in &q.choices {
                    clean_text(c, "choice", MAX_NAME)?;
                }
                if let Some(old) = self.question(&q.id) {
                    anyhow::ensure!(
                        old.run_id == q.run_id
                            && old.text == q.text
                            && old.choices == q.choices
                            && old.asked_ms == q.asked_ms,
                        "question ID was reused"
                    );
                } else {
                    self.data.questions.push(q.clone());
                }
            }
            RemotePayload::QuestionBatch { view } => {
                let run = &self.data.runs[index];
                anyhow::ensure!(
                    run.archived_ms.is_none() && run.status != RunStatus::Failed,
                    "run cannot ask questions"
                );
                self.data.ensure_active_workstream(&run.workstream_id)?;
                let b = &view.batch;
                request_identity(&b.request_id)?;
                request_identity(&b.id)?;
                validate_batch_input(&b.input)?;
                anyhow::ensure!(
                    b.run_id == event.run_id
                        && b.id.starts_with("qb_")
                        && b.version == 1
                        && b.submissions.is_empty()
                        && b.input.len() == view.questions.len()
                        && b.question_ids
                            == view
                                .questions
                                .iter()
                                .map(|q| q.id.clone())
                                .collect::<Vec<_>>(),
                    "invalid remote batch"
                );
                let mut ids = std::collections::BTreeSet::new();
                for (q, input) in view.questions.iter().zip(&b.input) {
                    request_identity(&q.id)?;
                    anyhow::ensure!(
                        ids.insert(&q.id)
                            && q.id.starts_with("q_")
                            && q.run_id == event.run_id
                            && q.batch_id.as_ref() == Some(&b.id)
                            && q.text == input.text
                            && q.choices == input.choices
                            && q.recommendation == input.recommendation
                            && q.status == QuestionStatus::Waiting
                            && q.answer.is_none()
                            && q.note.is_none()
                            && q.shared_note.is_none()
                            && q.wake_outcome.is_none()
                            && q.answered_ms.is_none(),
                        "invalid remote batch question"
                    );
                }
                if let Some(old) = self.data.question_batches.iter().find(|old| {
                    old.id == b.id || (old.run_id == b.run_id && old.request_id == b.request_id)
                }) {
                    anyhow::ensure!(
                        old.id == b.id
                            && old.run_id == b.run_id
                            && old.request_id == b.request_id
                            && old.input == b.input
                            && old.question_ids == b.question_ids,
                        "batch identity reused"
                    );
                } else {
                    anyhow::ensure!(
                        view.questions
                            .iter()
                            .all(|q| self.question(&q.id).is_none()),
                        "question identity reused"
                    );
                    self.data.question_batches.push(b.clone());
                    self.data.questions.extend(view.questions.clone());
                }
            }
            RemotePayload::Delivered { question_id } => {
                let q = self
                    .data
                    .questions
                    .iter_mut()
                    .find(|q| q.id == *question_id && q.run_id == event.run_id)
                    .context("delivery refers to another question")?;
                anyhow::ensure!(q.answer.is_some(), "delivery has no saved answer");
                if q.status != QuestionStatus::Dismissed {
                    q.status = QuestionStatus::Delivered;
                }
            }
            RemotePayload::Wake {
                question_id,
                outcome,
            } => {
                anyhow::ensure!(
                    matches!(
                        outcome,
                        InputOutcome::Submitted | InputOutcome::DeliveryUnknown
                    ),
                    "invalid wake outcome"
                );
                let q = self
                    .data
                    .questions
                    .iter_mut()
                    .find(|q| q.id == *question_id && q.run_id == event.run_id)
                    .context("wake refers to another question")?;
                anyhow::ensure!(q.answer.is_some(), "wake has no saved answer");
                q.wake_outcome = Some(*outcome);
                q.wake_wait = None;
            }
            // Answered by the hub once the event is accepted.
            RemotePayload::Work { .. }
            | RemotePayload::Message { .. }
            | RemotePayload::Wait { .. }
            | RemotePayload::CancelWait { .. }
            | RemotePayload::Withdraw { .. } => {}
            RemotePayload::Tool { request } => {
                let request: crate::daemon::Request = serde_json::from_value(request.clone())?;
                // The report handler saves this transport receipt in the same state
                // commit as the report and its ledger outbox. Exact report IDs also
                // remain idempotent if a caller retries with a different event ID.
                self.data
                    .remote_event_ids
                    .insert(format!("{spoke}:{}", event.id));
                return match request {
                    crate::daemon::Request::ReportArtifact {
                        declared_type,
                        type_detection,
                        run_id,
                        report_id,
                        reference,
                        group,
                        title,
                        handoff,
                    } => {
                        anyhow::ensure!(
                            run_id == event.run_id,
                            "outbox operation belongs to another run"
                        );
                        anyhow::ensure!(
                            !matches!(reference, crate::artifacts::ArtifactReference::File { .. }),
                            "execution-host file report must be normalized on its host"
                        );
                        self.report_typed_artifact(
                            &run_id,
                            &report_id,
                            reference,
                            group,
                            &title,
                            handoff,
                            declared_type,
                            type_detection,
                        )
                        .map(|_| ())
                    }
                    crate::daemon::Request::ReportPush {
                        run_id,
                        report_id,
                        repository,
                        reference,
                        sha,
                    } => {
                        anyhow::ensure!(
                            run_id == event.run_id,
                            "outbox operation belongs to another run"
                        );
                        // Dated by the spoke, so a report delivered after a merge
                        // is not taken for later work. A slow spoke clock can do
                        // the opposite; a fast one cannot date it later than now.
                        self.report_push_at(
                            &run_id,
                            &report_id,
                            &repository,
                            &reference,
                            sha.as_deref(),
                            event.emitted_ms.min(now_ms()),
                        )
                        .map(|_| ())
                    }
                    _ => anyhow::bail!("outbox operation is not an authorized run report"),
                };
            }
        }
        self.data
            .remote_event_ids
            .insert(format!("{spoke}:{}", event.id));
        self.save()
    }
}

/// Per-run delivery queue. Every transition is saved before it is acted on, so
/// a crash leaves a record that says what may have happened.
impl Store {
    pub fn deliveries_for(&self, run_id: &str) -> Vec<DeliveryView> {
        self.delivery_views(|d| d.run_id == run_id)
    }

    /// The messages `run_id` sent, in their recipients' queues.
    pub fn deliveries_from(&self, run_id: &str) -> Vec<DeliveryView> {
        self.delivery_views(|d| d.from_run.as_deref() == Some(run_id))
    }

    fn delivery_views(&self, wanted: impl Fn(&Delivery) -> bool) -> Vec<DeliveryView> {
        self.data
            .deliveries
            .iter()
            .filter(|d| wanted(d))
            .map(|d| {
                let edit = self.data.delivery_edits.get(&d.request_id);
                DeliveryView {
                    delivery: d.clone(),
                    revision: edit.map_or(0, |e| e.revision),
                    edited_ms: edit.map(|e| e.edited_ms),
                }
            })
            .collect()
    }

    pub fn delivery(&self, request_id: &str) -> Option<Delivery> {
        self.data
            .deliveries
            .iter()
            .find(|d| d.request_id == request_id)
            .cloned()
    }

    /// Apply `f` to the records and save; any error restores the previous records.
    fn with_deliveries<T>(&mut self, f: impl FnOnce(&mut Vec<Delivery>) -> Result<T>) -> Result<T> {
        let previous = self.data.deliveries.clone();
        let out = match f(&mut self.data.deliveries) {
            Ok(out) => out,
            Err(error) => {
                self.data.deliveries = previous;
                return Err(error);
            }
        };
        if let Err(error) = self.save() {
            self.data.deliveries = previous;
            return Err(error);
        }
        Ok(out)
    }

    /// Freeze an owner prompt behind the run's earlier ones. A repeated request
    /// ID returns the existing record and never queues a second copy.
    pub fn enqueue_owner_prompt(
        &mut self,
        run_id: &str,
        request_id: &str,
        content: &str,
    ) -> Result<Delivery> {
        anyhow::ensure!(
            !request_id.is_empty()
                && request_id.len() <= 200
                && request_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)),
            "invalid prompt request ID"
        );
        if let Some(existing) = self.delivery(request_id) {
            // The text now stored, or the text first queued under this ID (a
            // retry whose reply was lost after an edit), is the same prompt.
            let original = self.data.delivery_edits.get(request_id).is_some_and(|e| {
                e.original_hash
                    == crate::sha256_hex(format!("{}\0{content}", existing.salt).as_bytes())
            });
            anyhow::ensure!(
                existing.run_id == run_id
                    && existing.origin == DeliveryOrigin::Owner
                    && (existing.content == content || original),
                "prompt request ID is bound to a different prompt"
            );
            return Ok(existing);
        }
        let run = self
            .data
            .runs
            .iter()
            .find(|r| r.id == run_id)
            .context("unknown run")?;
        anyhow::ensure!(
            run.archived_ms.is_none(),
            "Restore this archived run before sending it a prompt"
        );
        check_prompt_text(content)?;
        anyhow::ensure!(
            run.exited_ms.is_none(),
            "The agent exited; resume it explicitly before sending a prompt"
        );
        anyhow::ensure!(
            !self.data.unresolved_prompt(run_id),
            "An earlier prompt has unknown delivery; inspect the pane and dismiss it first"
        );
        let queued = self
            .data
            .deliveries
            .iter()
            .filter(|d| {
                d.run_id == run_id
                    && d.origin == DeliveryOrigin::Owner
                    && d.state == DeliveryState::Queued
            })
            .count();
        anyhow::ensure!(
            queued < DELIVERY_QUEUE_CAP,
            "Queue full: {DELIVERY_QUEUE_CAP} prompts already wait for this run. Drop one or wait for them to send"
        );
        let record = Delivery::queued(request_id, run_id, DeliveryOrigin::Owner, content);
        self.with_deliveries(|all| {
            all.push(record.clone());
            Ok(record)
        })
    }

    /// Whether the run's pane is taking or just took typed input, for Exit,
    /// auto-close and the next saved-answer wake: an owner prompt being typed,
    /// awaiting its first turn or settling, or a saved-answer wake typed (or
    /// being typed, or failed after typing may have begun) within the settle
    /// window. One predicate, so no input source types behind another.
    pub fn settling_hold(&self, run_id: &str, now: u64) -> Option<InputHold> {
        if self.data.prompt_in_flight(run_id, now) {
            Some(InputHold::OwnerPrompt)
        } else if self.wake_holds(run_id, now) {
            Some(InputHold::SavedAnswer)
        } else {
            None
        }
    }

    pub fn input_settling(&self, run_id: &str, now: u64) -> bool {
        self.settling_hold(run_id, now).is_some()
    }

    #[cfg(test)]
    pub fn wake_marker(&self, run_id: &str) -> Option<u64> {
        self.wake_typed_ms.get(run_id).copied()
    }

    /// Test clock: pretend the run's last wake was recorded `by_ms` earlier.
    #[cfg(test)]
    pub fn backdate_wake_marker(&mut self, run_id: &str, by_ms: u64) {
        if let Some(typed) = self.wake_typed_ms.get_mut(run_id) {
            *typed = typed.saturating_sub(by_ms);
        }
    }

    /// A saved-answer wake is mid-send, or was recorded within the settle window.
    fn wake_holds(&self, run_id: &str, now: u64) -> bool {
        self.data.wake_sending(run_id)
            || self
                .wake_typed_ms
                .get(run_id)
                .is_some_and(|typed| now.saturating_sub(*typed) < DELIVERY_SETTLE_MS)
    }

    /// The record at the head of the run's queue, only while it is still
    /// `queued`: the prompt that is waiting its turn, whatever it waits for.
    pub fn waiting_head(&self, run_id: &str) -> Option<Delivery> {
        queue_head(&self.data.deliveries, run_id)
            .filter(|head| head.state == DeliveryState::Queued)
            .cloned()
    }

    /// The head that may be attempted now: the waiting head, once it is not
    /// held by a recent edit and no input is settling into the pane (the one
    /// shared predicate, `input_settling`). An earlier uncertain attempt stands
    /// in front of it as the head itself, so it is never skipped.
    pub fn next_deliverable(&self, run_id: &str, now: u64) -> Option<Delivery> {
        let head = self.waiting_head(run_id)?;
        if self.delivery_edit_held(&head.request_id, now) {
            return None;
        }
        (!self.input_settling(run_id, now)).then_some(head)
    }

    /// Whether a recent edit holds this prompt back at `now`.
    pub fn delivery_edit_held(&self, request_id: &str, now: u64) -> bool {
        self.data
            .delivery_edits
            .get(request_id)
            .is_some_and(|e| now < e.hold_until_ms)
    }

    /// When a saved-answer wake is what keeps the waiting head from being sent,
    /// say so on the head. A recent-edit hold is checked first: it holds the
    /// head whatever the wake is doing, so it is the cause to show (and its
    /// own wait note is not overwritten).
    pub fn note_saved_answer_wait(&mut self, run_id: &str, now: u64) {
        let Some(waiting) = self.waiting_head(run_id) else {
            return;
        };
        if self.delivery_edit_held(&waiting.request_id, now)
            || self.settling_hold(run_id, now) != Some(InputHold::SavedAnswer)
        {
            return;
        }
        self.note_delivery_wait(run_id, &waiting.request_id, InputHold::SavedAnswer.reason());
    }

    /// Persist intent to send. Only the head can be claimed, and only once.
    pub fn claim_delivery(&mut self, run_id: &str, request_id: &str) -> Result<Delivery> {
        let held_until = self
            .data
            .delivery_edits
            .get(request_id)
            .map_or(0, |e| e.hold_until_ms);
        self.with_deliveries(|all| {
            let first = queue_head(all, run_id)
                .context("no queued prompt")?
                .request_id
                .clone();
            anyhow::ensure!(
                first == request_id,
                "an earlier prompt is still ahead of this one"
            );
            let head = all
                .iter_mut()
                .find(|d| d.request_id == first)
                .context("no queued prompt")?;
            anyhow::ensure!(
                head.state == DeliveryState::Queued,
                "this prompt is already sending or needs review"
            );
            anyhow::ensure!(
                now_ms() >= held_until,
                "this prompt was just edited and is held briefly"
            );
            head.state = DeliveryState::Submitting;
            head.updated_ms = now_ms();
            head.detail = "Sending; input may already be on its way".into();
            Ok(head.clone())
        })
    }

    pub fn settle_delivery(
        &mut self,
        run_id: &str,
        request_id: &str,
        to: DeliveryState,
        detail: &str,
    ) -> Result<Delivery> {
        self.with_deliveries(|all| {
            let record = all
                .iter_mut()
                .find(|d| d.run_id == run_id && d.request_id == request_id)
                .context("unknown prompt")?;
            use DeliveryState::*;
            anyhow::ensure!(
                matches!(
                    (record.state, to),
                    (Submitting, Submitted | Failed | Unknown)
                        | (Queued, Failed)
                        | (Submitted, Delivered)
                ),
                "a {:?} prompt cannot become {:?}",
                record.state,
                to
            );
            record.state = to;
            record.updated_ms = now_ms();
            record.detail = detail.into();
            Ok(record.clone())
        })
    }

    /// Record an outcome that is already known, even if it cannot be saved yet:
    /// the input was sent, so memory must not keep saying `submitting`. The next
    /// successful save persists it.
    pub fn settle_delivery_forced(
        &mut self,
        run_id: &str,
        request_id: &str,
        to: DeliveryState,
        detail: &str,
    ) -> Option<Delivery> {
        match self.settle_delivery(run_id, request_id, to, detail) {
            Ok(record) => Some(record),
            Err(error) => {
                eprintln!("could not save prompt outcome; keeping it in memory: {error:#}");
                let record = self
                    .data
                    .deliveries
                    .iter_mut()
                    .find(|d| d.run_id == run_id && d.request_id == request_id)?;
                if record.state == DeliveryState::Submitting {
                    record.state = to;
                    record.updated_ms = now_ms();
                    record.detail = detail.into();
                }
                let record = record.clone();
                let _ = self.save();
                Some(record)
            }
        }
    }

    /// Keep the mark taken as the text was typed; the send's settlement saves it.
    pub fn note_turn_mark(&mut self, run_id: &str, request_id: &str, mark: TurnMark) {
        if let Some(record) = self
            .data
            .deliveries
            .iter_mut()
            .find(|d| d.run_id == run_id && d.request_id == request_id)
        {
            record.turn_mark = Some(mark);
        }
    }

    /// A submission whose turn was never observed is uncertain: it blocks the
    /// queue until the owner dismisses it and is never sent again.
    pub fn expire_submitted(&mut self, run_id: &str, now: u64) -> usize {
        self.unknown_submitted(
            run_id,
            now,
            DELIVERY_OBSERVE_MS,
            "No turn was observed within 60 seconds of submission; delivery is unknown and the prompt will not be sent again",
        )
    }

    /// The run ended or was archived after a submission: whether the turn ran
    /// can no longer be observed, so the prompt is unknown now.
    pub fn settle_submitted_unknown(&mut self, run_id: &str, now: u64) -> usize {
        self.unknown_submitted(
            run_id,
            now,
            0,
            "The run ended before a turn was observed; delivery is unknown and the prompt will not be sent again",
        )
    }

    /// The pane's identity changed: the turn can no longer be proven.
    pub fn settle_submitted_identity_lost(&mut self, run_id: &str, now: u64) -> usize {
        self.unknown_submitted(
            run_id,
            now,
            0,
            "The terminal no longer matches the run, so a turn can not be observed; delivery is unknown and the prompt will not be sent again",
        )
    }

    /// Upper bound on a submission, counted from the wall clock whether or not
    /// the pane could be observed.
    pub fn cap_submitted(&mut self, run_id: &str, now: u64) -> usize {
        self.unknown_submitted(
            run_id,
            now,
            DELIVERY_CAP_MS,
            "No turn was observed within 10 minutes of submission; delivery is unknown and the prompt will not be sent again",
        )
    }

    fn unknown_submitted(&mut self, run_id: &str, now: u64, min_age: u64, why: &str) -> usize {
        let due: Vec<String> = self
            .data
            .deliveries
            .iter()
            .filter(|d| {
                d.run_id == run_id
                    && d.state == DeliveryState::Submitted
                    && now.saturating_sub(d.updated_ms) >= min_age
            })
            .map(|d| d.request_id.clone())
            .collect();
        if due.is_empty() {
            return 0;
        }
        let saved = self.with_deliveries(|all| {
            for d in all.iter_mut().filter(|d| due.contains(&d.request_id)) {
                d.state = DeliveryState::Unknown;
                d.updated_ms = now_ms();
                d.detail = why.into();
            }
            Ok(())
        });
        if saved.is_err() {
            // Keep the uncertainty in memory; the next save persists it.
            for d in self
                .data
                .deliveries
                .iter_mut()
                .filter(|d| due.contains(&d.request_id))
            {
                d.state = DeliveryState::Unknown;
                d.detail = why.into();
            }
        }
        due.len()
    }

    /// Say why the head waits. Saved only when the reason changed.
    pub fn note_delivery_wait(&mut self, run_id: &str, request_id: &str, detail: &str) {
        let changed = self.data.deliveries.iter().any(|d| {
            d.run_id == run_id
                && d.request_id == request_id
                && d.state == DeliveryState::Queued
                && d.detail != detail
        });
        if !changed {
            return;
        }
        let _ = self.with_deliveries(|all| {
            if let Some(d) = all
                .iter_mut()
                .find(|d| d.run_id == run_id && d.request_id == request_id)
            {
                d.detail = detail.into();
            }
            Ok(())
        });
    }

    /// Nothing was sent and nothing will be: every queued prompt fails.
    pub fn fail_queued_deliveries(&mut self, run_id: &str, reason: &str) -> Result<usize> {
        let count = self
            .data
            .deliveries
            .iter()
            .filter(|d| d.run_id == run_id && d.state == DeliveryState::Queued)
            .count();
        if count == 0 {
            return Ok(0);
        }
        self.with_deliveries(|all| {
            for d in all
                .iter_mut()
                .filter(|d| d.run_id == run_id && d.state == DeliveryState::Queued)
            {
                d.state = DeliveryState::Failed;
                d.updated_ms = now_ms();
                d.detail = reason.into();
            }
            Ok(())
        })?;
        Ok(count)
    }

    /// Settle the run's submitted prompt as delivered only on evidence that a
    /// turn ran after it: the pane is working now, or Herdr completed a turn
    /// since the send that no observation caught running.
    pub fn mark_delivered(&mut self, run_id: &str, observed_ms: u64, pane: &Pane) -> Result<usize> {
        let working = pane.agent_status.as_deref() == Some("working");
        let proven = |d: &Delivery| {
            d.run_id == run_id
                && d.state == DeliveryState::Submitted
                && d.updated_ms < observed_ms
                && (working
                    || d.turn_mark
                        .as_ref()
                        .is_some_and(|mark| mark.completed_since(pane)))
        };
        let count = self.data.deliveries.iter().filter(|d| proven(d)).count();
        if count == 0 {
            return Ok(0);
        }
        self.with_deliveries(|all| {
            for d in all.iter_mut().filter(|d| proven(d)) {
                d.state = DeliveryState::Delivered;
                d.updated_ms = observed_ms;
                d.detail = if working {
                    "A turn started after the prompt was submitted".into()
                } else {
                    "A turn completed after the prompt was submitted".into()
                };
            }
            Ok(())
        })?;
        Ok(count)
    }

    /// Replace the text of a queued prompt. The record keeps its place and its
    /// request ID and gains a revision. It is atomic against the send claim
    /// (both run under the store lock): a prompt already claimed is refused.
    /// The same text again changes nothing, so a retried edit is harmless.
    pub fn edit_delivery(
        &mut self,
        run_id: &str,
        request_id: &str,
        content: &str,
    ) -> Result<DeliveryView> {
        let current = self
            .data
            .deliveries
            .iter()
            .find(|d| d.run_id == run_id && d.request_id == request_id)
            .context("unknown prompt")?
            .clone();
        anyhow::ensure!(
            current.origin == DeliveryOrigin::Owner,
            "Only owner prompts can be edited here"
        );
        match current.state {
            DeliveryState::Queued => {}
            DeliveryState::Submitting => {
                anyhow::bail!("Already sending; it can no longer be edited")
            }
            DeliveryState::Submitted | DeliveryState::Delivered => {
                anyhow::bail!("Already sent; it can no longer be edited")
            }
            DeliveryState::Unknown => {
                anyhow::bail!("Delivery is unknown; dismiss it first, then send a new prompt")
            }
            DeliveryState::Failed => {
                anyhow::bail!("Nothing was sent and this prompt failed; send a new prompt instead")
            }
            DeliveryState::Dropped => {
                anyhow::bail!("This prompt was dropped; send a new prompt instead")
            }
        }
        check_prompt_text(content)?;
        let view = |s: &Self| {
            s.deliveries_for(run_id)
                .into_iter()
                .find(|d| d.request_id == request_id)
                .context("unknown prompt")
        };
        if current.content == content {
            return view(self);
        }
        let now = now_ms();
        let revision = self
            .data
            .delivery_edits
            .get(request_id)
            .map_or(0, |e| e.revision)
            + 1;
        let previous_edits = self.data.delivery_edits.clone();
        let original_hash = self
            .data
            .delivery_edits
            .get(request_id)
            .map_or_else(|| current.content_hash.clone(), |e| e.original_hash.clone());
        self.data.delivery_edits.insert(
            request_id.to_string(),
            DeliveryEdit {
                revision,
                edited_ms: now,
                hold_until_ms: now + DELIVERY_EDIT_HOLD_MS,
                original_hash,
            },
        );
        let saved = self.with_deliveries(|all| {
            let record = all
                .iter_mut()
                .find(|d| d.run_id == run_id && d.request_id == request_id)
                .context("unknown prompt")?;
            record.content = content.into();
            record.content_hash =
                crate::sha256_hex(format!("{}\0{content}", record.salt).as_bytes());
            record.updated_ms = now;
            record.detail = "Edited by the owner; queued until the run is verified idle".into();
            Ok(())
        });
        if let Err(error) = saved {
            self.data.delivery_edits = previous_edits;
            return Err(error);
        }
        view(self)
    }

    /// Drop a queued prompt, or dismiss an unknown one. A prompt already
    /// claimed for sending can no longer be changed.
    pub fn drop_delivery(&mut self, run_id: &str, request_id: &str) -> Result<Delivery> {
        self.with_deliveries(|all| {
            let record = all
                .iter_mut()
                .find(|d| d.run_id == run_id && d.request_id == request_id)
                .context("unknown prompt")?;
            anyhow::ensure!(
                record.origin != DeliveryOrigin::Handoff,
                "Only queued input and wait notices can be dropped here"
            );
            match record.state {
                DeliveryState::Queued => {
                    record.state = DeliveryState::Dropped;
                    record.detail = "Dropped by the owner; never sent".into();
                }
                DeliveryState::Unknown if record.dismissed_ms.is_some() => {
                    // A retry after a lost reply: nothing changes.
                    return Ok(record.clone());
                }
                DeliveryState::Unknown => {
                    record.dismissed_ms = Some(now_ms());
                    record.detail = "Dismissed by the owner; delivery stays unknown".into();
                }
                DeliveryState::Submitting => {
                    anyhow::bail!("Already sending; it can no longer be dropped")
                }
                state => anyhow::bail!(
                    "This prompt is {state:?}; only queued or unknown prompts can be dropped"
                ),
            }
            record.updated_ms = now_ms();
            Ok(record.clone())
        })
    }
}

/// A map-ticket source for tests that need a run launched from a ticket.
#[cfg(test)]
pub(crate) fn map_ticket_preview(workstream_id: &str) -> crate::planning::SourcePreview {
    use crate::planning::{MapSource, RunSource};
    let source = MapSource {
        host: "local".into(),
        checkout: "/c".into(),
        path: ".scratch/m".into(),
        spoke_id: None,
        herdr_session: "none".into(),
    };
    crate::planning::SourcePreview {
        request: crate::planning::SourceRequest::Document {
            attachment_id: "a".into(),
        },
        options: Default::default(),
        source: RunSource::Map {
            map_id: "m".into(),
            ticket: 7,
            ticket_path: "7.md".into(),
            revision: "r".into(),
            source: source.clone(),
            registration: Box::new(source),
        },
        settings: crate::workflow::EffectiveLaunch {
            agent_kind: AgentKind::None,
            workstream_id: workstream_id.into(),
            workflow_id: "wf".into(),
            workflow_revision: 1,
            workflow_name: "Frozen".into(),
            host: "local".into(),
            cwd: "/tmp".into(),
            cli: "claude".into(),
            model: None,
            instructions: String::new(),
            prompt: String::new(),
            final_prompt: String::new(),
        },
        execution_spoke_id: None,
        execution_session: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[String]) -> Vec<&str> {
        items.iter().map(String::as_str).collect()
    }
    fn project_order(store: &Store) -> Vec<String> {
        store.data.projects.iter().map(|p| p.name.clone()).collect()
    }
    fn archive_stub() -> Option<crate::lifecycle::Archive> {
        Some(crate::lifecycle::Archive {
            at_ms: 1,
            action_id: "a".into(),
            cascade: None,
        })
    }

    const REGISTRY: &str = "# owner notes\n[[projects]]\nid = \"p1\"\nname = \"Alpha\"   # main\nslug = \"alpha\"\n\n[[workstreams]]\nid = \"w1\"\nproject_id = \"p1\"\nname = \"Work\"\nslug = \"work\"\n";

    fn registry_store(dir: &Path, text: &str) -> Result<Store> {
        let registry = dir.join("registry.toml");
        std::fs::write(&registry, text).unwrap();
        let loaded = crate::registry::RegistryHandle::open(&registry)?;
        Store::open_full(state_path(dir), loaded, None)
    }

    #[test]
    fn a_registry_supplies_projects_and_keeps_them_out_of_state_json() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = registry_store(dir.path(), REGISTRY).unwrap();
        assert_eq!(project_order(&store), ["Alpha"]);
        let second = store.create_project("Beta").unwrap();
        store.create_workstream(&second.id, "Beta work").unwrap();
        let state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(state_path(dir.path())).unwrap()).unwrap();
        for key in ["projects", "workstreams", "workflows"] {
            assert!(state.get(key).is_none(), "{key} stays in the registry");
        }
        let text = std::fs::read_to_string(dir.path().join("registry.toml")).unwrap();
        assert!(text.starts_with("# owner notes\n[[projects]]"), "{text}");
        assert!(text.contains("name = \"Alpha\"   # main"), "{text}");
        assert!(text.contains("Beta work"), "{text}");
        let reopened = registry_store(dir.path(), &text).unwrap();
        assert_eq!(project_order(&reopened), ["Alpha", "Beta"]);
    }

    #[test]
    fn a_save_that_leaves_the_registry_entries_alone_does_not_render_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = registry_store(dir.path(), REGISTRY).unwrap();
        let run = store.create_run("w1", "claude", "/tmp", "s").unwrap();
        let renders = || crate::registry::RENDERS.with(|n| n.get());
        let before = renders();
        store
            .update_run(&run.id, |r| r.detail = "working".into())
            .unwrap();
        assert_eq!(renders(), before, "a run save skips the registry render");
        store.set_project_priority("p1", Priority::Now).unwrap();
        assert!(renders() > before, "a registry change still renders");
        let text = std::fs::read_to_string(dir.path().join("registry.toml")).unwrap();
        assert!(text.contains("priority"), "{text}");
    }

    #[test]
    fn a_registry_that_omits_state_entries_refuses_to_open() {
        let dir = tempfile::tempdir().unwrap();
        let mut legacy = Store::open(state_path(dir.path())).unwrap();
        legacy.create_project("Old").unwrap();
        let error = registry_store(dir.path(), REGISTRY).err().unwrap();
        assert!(format!("{error:#}").contains("still holds"), "{error:#}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("registry.toml")).unwrap(),
            REGISTRY
        );
    }

    #[test]
    fn a_hand_edit_made_while_running_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = registry_store(dir.path(), REGISTRY).unwrap();
        let edited = format!("{REGISTRY}# added by hand\n");
        std::fs::write(dir.path().join("registry.toml"), &edited).unwrap();
        assert!(store.set_project_priority("p1", Priority::Now).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("registry.toml")).unwrap(),
            edited
        );
    }

    #[test]
    fn a_state_json_loss_keeps_the_registry_and_its_ids() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = registry_store(dir.path(), REGISTRY).unwrap();
        store.set_project_priority("p1", Priority::Now).unwrap();
        std::fs::remove_file(state_path(dir.path())).unwrap();
        let text = std::fs::read_to_string(dir.path().join("registry.toml")).unwrap();
        let reopened = registry_store(dir.path(), &text).unwrap();
        assert_eq!(reopened.data.projects[0].id, "p1");
        assert_eq!(reopened.data.projects[0].priority, Priority::Now);
    }

    #[test]
    fn a_bad_registry_refuses_to_open_and_is_never_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let bad = "[[projects]]\nid = \"p1\"\nname = \"A\"\n\n[[projects]]\nname = \"B\"\n";
        let error = registry_store(dir.path(), bad).err().unwrap();
        assert!(
            format!("{error:#}").contains("registry.toml:5"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("registry.toml")).unwrap(),
            bad
        );
        assert!(!state_path(dir.path()).exists());
    }

    #[test]
    fn a_run_whose_workstream_is_missing_is_reported_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = registry_store(dir.path(), REGISTRY).unwrap();
        let run = store.create_run("w1", "claude", "/tmp", "demo").unwrap();
        assert!(store.unknown_workstreams().is_empty());
        store
            .update_run(&run.id, |r| r.workstream_id = "w_gone".into())
            .unwrap();
        assert_eq!(store.unknown_workstreams()["w_gone"], 1);
        assert_eq!(store.data.runs.len(), 1, "history is kept");
        assert!(store.data.workstreams.iter().all(|w| w.id != "w_gone"));
    }

    #[test]
    fn ack_attention_keeps_the_newest_version_persists_and_caps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = Store::open(path.clone()).unwrap();
        store.ack_attention("t:run", 50).unwrap();
        store.ack_attention("t:run", 20).unwrap();
        assert_eq!(
            store.data.queue_acks["t:run"], 50,
            "an older ack never lowers the version"
        );
        store.ack_attention("t:run", 90).unwrap();
        assert!(store.ack_attention("", 1).is_err());
        let reopened = Store::open(path).unwrap();
        assert_eq!(reopened.data.queue_acks["t:run"], 90);
        for n in 0..(QUEUE_ACK_CAP as u64 + 5) {
            store.ack_attention(&format!("item{n}"), 100 + n).unwrap();
        }
        assert_eq!(store.data.queue_acks.len(), QUEUE_ACK_CAP);
        assert!(store
            .data
            .queue_acks
            .contains_key(&format!("item{}", QUEUE_ACK_CAP + 4)));
    }

    #[test]
    fn move_project_swaps_with_the_nearest_neighbour_in_its_bucket() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut store = Store::open(&path).unwrap();
        let a = store.create_project("A").unwrap();
        let b = store.create_project("B").unwrap();
        store.create_project("C").unwrap();
        let moved = store.move_project(&b.id, Direction::Up).unwrap();
        assert_eq!(moved.id, b.id);
        assert_eq!(names(&project_order(&store)), ["B", "A", "C"]);
        store.move_project(&a.id, Direction::Down).unwrap();
        assert_eq!(names(&project_order(&store)), ["B", "C", "A"]);
        let reopened = Store::open(&path).unwrap();
        assert_eq!(names(&project_order(&reopened)), ["B", "C", "A"]);
    }

    #[test]
    fn move_at_the_bucket_edge_is_a_successful_no_op() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let a = store.create_project("A").unwrap();
        let b = store.create_project("B").unwrap();
        let before = store.data.clone();
        assert_eq!(store.move_project(&a.id, Direction::Up).unwrap().id, a.id);
        assert_eq!(store.move_project(&b.id, Direction::Down).unwrap().id, b.id);
        assert_eq!(store.data, before);
    }

    #[test]
    fn move_skips_neighbours_in_other_buckets_and_archived_items() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let a = store.create_project("A").unwrap();
        let x = store.create_project("X").unwrap();
        let gone = store.create_project("Gone").unwrap();
        let c = store.create_project("C").unwrap();
        store.set_project_priority(&x.id, Priority::Later).unwrap();
        store.data.projects[2].archive = archive_stub();
        store.save().unwrap();
        // C's nearest ranked neighbour above is A: X is another bucket, Gone is archived.
        store.move_project(&c.id, Direction::Up).unwrap();
        assert_eq!(names(&project_order(&store)), ["C", "X", "Gone", "A"]);
        // The skipped items keep their positions relative to each other.
        store.move_project(&c.id, Direction::Down).unwrap();
        assert_eq!(names(&project_order(&store)), ["A", "X", "Gone", "C"]);
        // An archived project holds no rank, so moving it changes nothing.
        let before = store.data.clone();
        store.move_project(&gone.id, Direction::Up).unwrap();
        assert_eq!(store.data, before);
        // A project alone in its bucket has nowhere to go.
        store.move_project(&x.id, Direction::Up).unwrap();
        assert_eq!(store.data, before);
        let _ = a;
    }

    #[test]
    fn move_workstream_stays_inside_its_project() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let p = store.create_project("P").unwrap();
        let q = store.create_project("Q").unwrap();
        let w1 = store.create_workstream(&p.id, "w1").unwrap();
        store.create_workstream(&q.id, "q1").unwrap();
        let w2 = store.create_workstream(&p.id, "w2").unwrap();
        let order = |s: &Store| -> Vec<String> {
            s.data.workstreams.iter().map(|w| w.name.clone()).collect()
        };
        store.move_workstream(&w2.id, Direction::Up).unwrap();
        assert_eq!(names(&order(&store)), ["w2", "q1", "w1"]);
        let before = store.data.clone();
        store.move_workstream(&w2.id, Direction::Up).unwrap();
        assert_eq!(store.data, before, "q1 belongs to another project");
        store
            .set_workstream_priority(&w1.id, Priority::Now)
            .unwrap();
        store.move_workstream(&w1.id, Direction::Up).unwrap();
        assert_eq!(
            store.data.workstreams[2].id, w1.id,
            "other bucket is skipped"
        );
    }

    #[test]
    fn move_with_an_unknown_id_is_an_error_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        store.create_project("A").unwrap();
        let before = store.data.clone();
        let e = store.move_project("missing", Direction::Up).unwrap_err();
        assert!(e.to_string().contains("unknown project missing"));
        let e = store
            .move_workstream("missing", Direction::Down)
            .unwrap_err();
        assert!(e.to_string().contains("unknown workstream missing"));
        assert_eq!(store.data, before);
    }

    #[test]
    fn failed_move_save_rolls_the_order_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut store = Store::open(&path).unwrap();
        let p = store.create_project("A").unwrap();
        let b = store.create_project("B").unwrap();
        let w1 = store.create_workstream(&p.id, "w1").unwrap();
        let w2 = store.create_workstream(&p.id, "w2").unwrap();
        let before = store.data.clone();
        // A directory in the way of the temporary file makes every save fail.
        let tmp = path.with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        assert!(store.move_project(&b.id, Direction::Up).is_err());
        assert!(store.move_workstream(&w2.id, Direction::Up).is_err());
        assert_eq!(store.data, before);
        std::fs::remove_dir(tmp).unwrap();
        store.move_workstream(&w2.id, Direction::Up).unwrap();
        assert_eq!(store.data.workstreams[0].id, w2.id);
        let _ = w1;
    }

    #[test]
    fn state_files_without_any_rank_data_load_in_file_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        {
            let mut store = Store::open(&path).unwrap();
            store.create_project("A").unwrap();
            store.create_project("B").unwrap();
        }
        let before = std::fs::read_to_string(&path).unwrap();
        assert!(!before.contains("rank"), "no new persisted field");
        let store = Store::open(&path).unwrap();
        assert_eq!(names(&project_order(&store)), ["A", "B"]);
    }

    #[test]
    fn ranked_lists_order_by_priority_then_position() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let a = store.create_project("A").unwrap();
        store.create_project("B").unwrap();
        let c = store.create_project("C").unwrap();
        store.set_project_priority(&a.id, Priority::Later).unwrap();
        store.set_project_priority(&c.id, Priority::Now).unwrap();
        let ranked: Vec<_> = store
            .ranked_projects()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(ranked, ["C", "B", "A"]);
        // The stored order is untouched, so a priority change keeps relative positions.
        assert_eq!(names(&project_order(&store)), ["A", "B", "C"]);
    }

    #[test]
    fn withdrawal_closes_only_the_run_s_own_waiting_questions() {
        let (_dir, mut s, run, view) = batch_fixture();
        let batch = WithdrawTarget::Batch(view.batch.id.clone());
        let single = s.ask_question(&run, "Ship it?", &[]).unwrap();
        let target = WithdrawTarget::Question(single.id.clone());
        assert!(s.withdraw_questions("run_other", &target).is_err());
        assert!(s.withdraw_questions("run_other", &batch).is_err());

        // The owner answered the first of the batch: that answer is returned.
        s.answer_question_batch(&view.batch.id, batch_submission(&view))
            .unwrap();
        let settled = s.withdraw_questions(&run, &batch).unwrap();
        assert_eq!(settled[0].status, QuestionStatus::AnswerSaved);
        assert_eq!(settled[0].answer.as_deref(), Some("green"));
        assert_eq!(settled[1].status, QuestionStatus::Withdrawn);
        assert_eq!(settled[1].text, "Anything else?");
        let version = s
            .question_batch(&run, &view.batch.id)
            .unwrap()
            .batch
            .version;
        assert_eq!(s.withdraw_questions(&run, &batch).unwrap(), settled);
        assert_eq!(
            s.question_batch(&run, &view.batch.id)
                .unwrap()
                .batch
                .version,
            version
        );

        let mut late = batch_submission(&view);
        late.request_id = "save-2".into();
        late.answers[0].question_id = view.questions[1].id.clone();
        let refused = s.answer_question_batch(&view.batch.id, late).unwrap_err();
        assert!(refused.to_string().contains("withdrew"), "{refused}");

        s.withdraw_questions(&run, &target).unwrap();
        let refused = s.answer_question(&single.id, "yes").unwrap_err();
        assert!(refused.to_string().contains("withdrew"), "{refused}");
        let dismissed = s.dismiss_question(&single.id).unwrap();
        assert_eq!(dismissed.status, QuestionStatus::Withdrawn);
        assert_eq!(s.question(&single.id).unwrap().answer, None);
    }

    fn batch_fixture() -> (tempfile::TempDir, Store, String, QuestionBatchView) {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let p = store.create_project("Batch project").unwrap();
        let w = store.create_workstream(&p.id, "Batch workstream").unwrap();
        let run = store.create_run(&w.id, "claude", "/tmp", "test").unwrap();
        let view = store
            .ask_question_batch(
                &run.id,
                "ask-1",
                vec![
                    BatchQuestionInput {
                        text: "PRIVATE_QUESTION".into(),
                        choices: vec!["blue".into(), "green".into()],
                        recommendation: Some("blue".into()),
                    },
                    BatchQuestionInput {
                        text: "Anything else?".into(),
                        choices: vec![],
                        recommendation: None,
                    },
                ],
            )
            .unwrap();
        (dir, store, run.id, view)
    }
    fn batch_submission(view: &QuestionBatchView) -> BatchSubmission {
        BatchSubmission {
            request_id: "save-1".into(),
            version: view.batch.version,
            answers: vec![BatchAnswer {
                question_id: view.questions[0].id.clone(),
                answer: "green".into(),
                note: Some("PRIVATE_NOTE".into()),
            }],
            shared_note: Some("PRIVATE_SHARED".into()),
        }
    }
    fn delivery_fixture(id: &str, run: &str, state: DeliveryState) -> Delivery {
        Delivery {
            request_id: id.into(),
            run_id: run.into(),
            origin: DeliveryOrigin::Owner,
            from_run: None,
            state,
            content: "body".into(),
            content_hash: "h".into(),
            salt: String::new(),
            created_ms: 1,
            updated_ms: 1,
            detail: String::new(),
            dismissed_ms: None,
            turn_mark: None,
        }
    }
    fn edit_fixture() -> DeliveryEdit {
        DeliveryEdit {
            revision: 1,
            edited_ms: 1,
            hold_until_ms: 1,
            original_hash: "o".into(),
        }
    }
    #[test]
    fn a_state_file_without_delivery_edits_loads() {
        let (dir, mut s, run, _) = batch_fixture();
        s.data
            .deliveries
            .push(delivery_fixture("old", &run, DeliveryState::Queued));
        s.save().unwrap();
        let path = state_path(dir.path());
        let mut json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            json.get("delivery_edits").is_none(),
            "empty map is not written"
        );
        json.as_object_mut().unwrap().remove("delivery_edits");
        std::fs::write(&path, json.to_string()).unwrap();
        let s = Store::open(path).unwrap();
        assert_eq!(s.deliveries_for(&run)[0].revision, 0);
        assert!(s.data.delivery_edits.is_empty());
    }
    #[test]
    fn pruning_removes_the_edit_entry_of_a_pruned_record() {
        let (_dir, mut s, run, _) = batch_fixture();
        s.data
            .deliveries
            .push(delivery_fixture("keep", &run, DeliveryState::Queued));
        s.data.deliveries.push(delivery_fixture(
            "gone",
            "no-such-run",
            DeliveryState::Queued,
        ));
        s.data.delivery_edits.insert("keep".into(), edit_fixture());
        s.data.delivery_edits.insert("gone".into(), edit_fixture());
        s.data
            .delivery_edits
            .insert("never-existed".into(), edit_fixture());
        prune_deliveries(&mut s.data);
        assert_eq!(s.data.delivery_edits.keys().collect::<Vec<_>>(), ["keep"]);
        s.data.deliveries.clear();
        prune_deliveries(&mut s.data);
        assert!(s.data.delivery_edits.is_empty());
    }

    #[test]
    fn a_refused_start_is_proven_never_started_only_while_failed_and_survives_restart() {
        let (dir, mut s, run, _) = batch_fixture();
        let failed = s
            .update_run(&run, |r| {
                r.status = RunStatus::Failed;
                r.start_refused_before_input = true;
            })
            .unwrap();
        assert!(failed.proven_never_started());
        let unknown = s
            .update_run(&run, |r| r.status = RunStatus::Unknown)
            .unwrap();
        assert!(!unknown.proven_never_started());
        assert!(!unknown.start_refused_before_input, "cleared with Failed");
        s.update_run(&run, |r| {
            r.status = RunStatus::Failed;
            r.start_refused_before_input = true;
        })
        .unwrap();
        drop(s);
        let s = Store::open(state_path(dir.path())).unwrap();
        let reloaded = s.data.runs.iter().find(|r| r.id == run).unwrap();
        assert!(reloaded.proven_never_started());
        // Old state files carry no such field.
        let mut value = serde_json::to_value(reloaded).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("start_refused_before_input");
        let old: Run = serde_json::from_value(value).unwrap();
        assert!(!old.start_refused_before_input);
    }

    #[test]
    fn a_legacy_unknown_line_limit_refusal_is_settled_as_never_started_on_open() {
        let (dir, mut s, run, _) = batch_fixture();
        s.update_run(&run, |r| {
            r.status = RunStatus::Unknown;
            r.detail = "Launch outcome unknown: `herdr agent start` on session 'default' failed (exit 1): input contains a 1207-byte line but the terminal is in canonical mode with a 1024-byte limit; wait for the shell prompt and retry".into();
        })
        .unwrap();
        drop(s);
        let s = Store::open(state_path(dir.path())).unwrap();
        let r = s.data.runs.iter().find(|r| r.id == run).unwrap();
        assert!(r.proven_never_started());
        assert!(r.detail.starts_with("Launch refused before any input"));
    }

    #[test]
    fn batch_atomic_subset_receipts_version_and_privacy_survive_restart() {
        let (dir, mut s, run, view) = batch_fixture();
        assert!(view.questions.iter().all(|q| q.answer.is_none()));
        let retry = s
            .ask_question_batch(&run, "ask-1", view.batch.input.clone())
            .unwrap();
        assert_eq!(view.batch, retry.batch);
        let mut changed = view.batch.input.clone();
        changed[0].text = "Changed".into();
        assert!(s.ask_question_batch(&run, "ask-1", changed).is_err());
        assert!(s.answer_question(&view.questions[0].id, "blue").is_err());
        let input = batch_submission(&view);
        let saved = s
            .answer_question_batch(&view.batch.id, input.clone())
            .unwrap();
        assert_eq!(saved.batch.version, 2);
        assert_eq!(saved.questions[0].status, QuestionStatus::AnswerSaved);
        assert_eq!(saved.questions[0].note.as_deref(), Some("PRIVATE_NOTE"));
        assert_eq!(
            saved.questions[0].shared_note.as_deref(),
            Some("PRIVATE_SHARED")
        );
        assert_eq!(saved.questions[1].status, QuestionStatus::Waiting);
        assert!(s
            .data
            .archive_warning_codes(&run)
            .contains(&"open_question".to_string()));
        drop(s);
        let mut s = Store::open(state_path(dir.path())).unwrap();
        assert_eq!(
            s.answer_question_batch(&view.batch.id, input.clone())
                .unwrap(),
            saved
        );
        let mut changed = input.clone();
        changed.answers[0].answer = "blue".into();
        assert!(s.answer_question_batch(&view.batch.id, changed).is_err());
        let mut stale = input;
        stale.request_id = "save-2".into();
        stale.answers[0].question_id = view.questions[1].id.clone();
        assert!(s
            .answer_question_batch(&view.batch.id, stale.clone())
            .is_err());
        stale.version = 2;
        stale.answers[0].answer = "PRIVATE_ANSWER".into();
        s.answer_question_batch(&view.batch.id, stale).unwrap();
        let ledger = std::fs::read_to_string(dir.path().join("ledger.jsonl")).unwrap();
        for secret in [
            "PRIVATE_QUESTION",
            "PRIVATE_NOTE",
            "PRIVATE_SHARED",
            "PRIVATE_ANSWER",
        ] {
            assert!(!ledger.contains(secret));
        }
    }
    #[test]
    fn a_batch_answer_for_a_missing_question_errors_and_the_transaction_restores() {
        let (_dir, mut s, _, view) = batch_fixture();
        let before = s.data.clone();
        let mut input = batch_submission(&view);
        input.answers.push(BatchAnswer {
            question_id: "q-not-in-state".into(),
            answer: "x".into(),
            note: None,
        });
        let index = s
            .data
            .question_batches
            .iter()
            .position(|b| b.id == view.batch.id)
            .unwrap();
        // Validation in answer_question_batch refuses this first, so drive the
        // closure's step directly: the earlier answers are applied, then the
        // missing one must error rather than panic.
        let result = s.transaction(|this| this.apply_batch_answers(index, &input));
        assert!(result.is_err());
        assert!(format!("{:#}", result.unwrap_err()).contains("q-not-in-state"));
        assert_eq!(s.data, before);
    }
    #[test]
    fn batch_invalid_subset_and_storage_failure_save_nothing() {
        let (dir, mut s, _, view) = batch_fixture();
        let before = s.data.clone();
        let mut input = batch_submission(&view);
        input.answers.push(BatchAnswer {
            question_id: view.questions[1].id.clone(),
            answer: " ".into(),
            note: None,
        });
        assert!(s.answer_question_batch(&view.batch.id, input).is_err());
        assert_eq!(s.data, before);
        let mut input = batch_submission(&view);
        input.answers.push(input.answers[0].clone());
        assert!(s.answer_question_batch(&view.batch.id, input).is_err());
        assert_eq!(s.data, before);
        let tmp = state_path(dir.path()).with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        assert!(s
            .answer_question_batch(&view.batch.id, batch_submission(&view))
            .is_err());
        assert_eq!(s.data, before);
        assert!(s
            .ask_question_batch(&view.batch.run_id, "ask-2", view.batch.input.clone())
            .is_err());
        assert_eq!(s.data, before);
        std::fs::remove_dir(tmp).unwrap();
        s.answer_question_batch(&view.batch.id, batch_submission(&view))
            .unwrap();
    }
    #[test]
    fn batch_answers_need_not_be_offered_choices() {
        let (_dir, mut s, _, view) = batch_fixture();
        let mut submission = batch_submission(&view);
        submission.answers[0].answer = "teal".into();
        let saved = s.answer_question_batch(&view.batch.id, submission).unwrap();
        assert_eq!(saved.questions[0].answer.as_deref(), Some("teal"));
    }

    #[test]
    fn batch_recommendations_bounds_scope_and_legacy_state() {
        let (_, mut s, run, view) = batch_fixture();
        assert!(s.question_batch("other-run", &view.batch.id).is_err());
        for bad in [
            vec![],
            vec![BatchQuestionInput {
                text: "Q".into(),
                choices: vec!["a".into()],
                recommendation: Some("b".into()),
            }],
            vec![BatchQuestionInput {
                text: "x".repeat(4001),
                choices: vec![],
                recommendation: None,
            }],
        ] {
            assert!(s.ask_question_batch(&run, "bad", bad).is_err());
        }
        let legacy:Question=serde_json::from_value(serde_json::json!({"id":"q_old","run_id":run,"text":"Q","choices":[],"status":"waiting","asked_ms":1})).unwrap();
        assert!(legacy.batch_id.is_none());
        assert!(legacy.note.is_none());
        let mut bad = batch_submission(&view);
        bad.shared_note = Some("x".repeat(4001));
        assert!(s.answer_question_batch(&view.batch.id, bad).is_err());
    }

    #[test]
    fn late_answer_to_dismissed_waiting_question_fails() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let project = store.create_project("P").unwrap();
        let workstream = store.create_workstream(&project.id, "W").unwrap();
        let run = store
            .create_run(&workstream.id, "claude", "/tmp", "demo")
            .unwrap();
        let question = store.ask_question(&run.id, "Which?", &[]).unwrap();
        store.dismiss_question(&question.id).unwrap();
        let error = store.answer_question(&question.id, "A").unwrap_err();
        assert!(error.to_string().contains("question was dismissed"));
    }

    #[test]
    fn failed_uncertain_input_acknowledgement_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut store = Store::open(&path).unwrap();
        let project = store.create_project("P").unwrap();
        let workstream = store.create_workstream(&project.id, "W").unwrap();
        let run = store
            .create_run(&workstream.id, "claude", "/tmp", "demo")
            .unwrap();
        store
            .update_run(&run.id, |run| {
                run.launch_prompt_outcome = Some(InputOutcome::DeliveryUnknown);
            })
            .unwrap();
        let expected = ["initial_task".to_string()];
        let tmp = path.with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        assert!(store
            .acknowledge_uncertain_inputs(&run.id, &expected)
            .is_err());
        assert!(store.data.runs[0]
            .unacknowledged_input_ids()
            .contains("initial_task"));
        std::fs::remove_dir(tmp).unwrap();
        store
            .acknowledge_uncertain_inputs(&run.id, &expected)
            .unwrap();
        let reopened = Store::open(path).unwrap();
        assert!(reopened.data.runs[0].unacknowledged_input_ids().is_empty());
    }

    #[test]
    fn archive_preserves_run_and_links_and_rolls_back_failed_saves() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        s.update_run(&r.id, |r| {
            r.status = RunStatus::Running;
            r.source_request_id = Some("original-claim".into());
        })
        .unwrap();
        assert!(s
            .data
            .archive_warning_codes(&r.id)
            .contains(&"unfinished".to_string()));
        s.report_completion(&r.id, "Done", true).unwrap();
        let q = s.ask_question(&r.id, "Choose", &[]).unwrap();
        assert!(s
            .data
            .archive_warning_codes(&r.id)
            .contains(&"open_question".to_string()));
        s.answer_question(&q.id, "yes").unwrap();
        assert!(s
            .data
            .archive_warning_codes(&r.id)
            .contains(&"saved_answer".to_string()));
        s.confirm_delivery(&q.id).unwrap();
        let before = s.data.clone();
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(s.set_run_archived(&r.id, true, None).is_err());
        assert_eq!(s.data, before);
        std::fs::remove_dir(path.with_extension("json.tmp")).unwrap();
        s.set_run_archived(&r.id, true, None).unwrap();
        assert!(!s.begin_launch_prompt(&r.id, None).unwrap());
        assert!(s.begin_trust_decision(&r.id, "trust", true).is_err());
        let archived = s.data.runs[0].clone();
        s.set_run_archived(&r.id, true, None).unwrap();
        assert_eq!(s.data.runs[0], archived, "repeated archive is idempotent");
        drop(s);
        let mut s = Store::open(&path).unwrap();
        assert_eq!(s.data.runs[0], archived);
        s.set_run_archived(&r.id, false, None).unwrap();
        assert_eq!(s.data.runs, before.runs);
        assert_eq!(s.data.questions, before.questions);
        assert_eq!(s.data.planning, before.planning);
        assert_eq!(s.data.artifact_data, before.artifact_data);
        let events = s.ledger_events().unwrap();
        assert_eq!(
            events.iter().filter(|e| e.kind == "run_archived").count(),
            1
        );
        assert_eq!(
            events.iter().filter(|e| e.kind == "run_restored").count(),
            1
        );
    }

    #[test]
    fn trust_decision_requires_a_current_claude_launch_waiting_for_trust() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let project = store.create_project("Trust").unwrap();
        let ws = store.create_workstream(&project.id, "Runs").unwrap();
        for (cli, status, awaiting) in [
            ("claude", RunStatus::Running, Some("trust_folder")),
            ("claude", RunStatus::Unknown, Some("trust_folder")),
            ("claude", RunStatus::Launching, None),
            ("codex", RunStatus::Launching, Some("trust_folder")),
        ] {
            let run = store.create_run(&ws.id, cli, "/tmp", "test").unwrap();
            store
                .update_run(&run.id, |r| {
                    r.status = status;
                    r.awaiting_owner = awaiting.map(str::to_owned);
                })
                .unwrap();
            assert!(store.begin_trust_decision(&run.id, "stale", true).is_err());
            assert!(store.data.runs.last().unwrap().trust_decision.is_none());
        }
    }

    #[test]
    fn a_wake_just_typed_holds_back_the_next_owner_prompt_for_the_settle_window() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "claude", "/tmp", "test").unwrap();
        let other = store.create_run(&ws.id, "claude", "/tmp", "other").unwrap();
        let question = store.ask_question(&run.id, "Which?", &[]).unwrap();
        for id in [&run.id, &other.id] {
            store
                .enqueue_owner_prompt(id, &format!("req-{id}"), "go")
                .unwrap();
        }
        let now = now_ms();
        // No wake: unchanged.
        assert!(store.next_deliverable(&run.id, now).is_some());
        // A wake still being typed holds the queue however long the send takes.
        store
            .set_wake_outcome(&question.id, InputOutcome::Sending)
            .unwrap();
        assert!(store.next_deliverable(&run.id, now_ms()).is_none());
        assert!(store
            .next_deliverable(&run.id, now_ms() + 10 * DELIVERY_SETTLE_MS)
            .is_none());
        let before = now_ms();
        store
            .set_wake_outcome(&question.id, InputOutcome::Submitted)
            .unwrap();
        let after = now_ms();
        assert!(store.next_deliverable(&run.id, after).is_none());
        assert!(store
            .next_deliverable(&run.id, before + DELIVERY_SETTLE_MS - 1)
            .is_none());
        assert!(store
            .next_deliverable(&run.id, after + DELIVERY_SETTLE_MS)
            .is_some());
        // Another run's prompt is never held by this run's wake.
        assert!(store.next_deliverable(&other.id, after).is_some());
    }

    #[test]
    fn delivery_admission_follows_the_shared_in_flight_predicate() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "claude", "/tmp", "test").unwrap();
        store.enqueue_owner_prompt(&run.id, "req-1", "a").unwrap();
        store.enqueue_owner_prompt(&run.id, "req-2", "b").unwrap();
        store.claim_delivery(&run.id, "req-1").unwrap();
        store
            .settle_delivery(&run.id, "req-1", DeliveryState::Submitted, "typed")
            .unwrap();
        store
            .settle_delivery(&run.id, "req-1", DeliveryState::Delivered, "seen")
            .unwrap();
        store.data.deliveries[0].updated_ms = 1_000_000;
        store.data.delivery_edits.clear();
        // Across the whole window and its edges, the queue head is admitted
        // exactly when the shared predicate says nothing is in flight.
        for now in [
            0,
            999_999,
            1_000_000,
            1_000_000 + DELIVERY_SETTLE_MS - 1,
            1_000_000 + DELIVERY_SETTLE_MS,
            1_000_000 + 10 * DELIVERY_SETTLE_MS,
        ] {
            assert_eq!(
                store.next_deliverable(&run.id, now).is_some(),
                !store.data.prompt_in_flight(&run.id, now),
                "at {now}"
            );
        }
        assert!(store.data.prompt_in_flight(&run.id, 1_000_000));
        assert!(store
            .next_deliverable(&run.id, 1_000_000 + DELIVERY_SETTLE_MS)
            .is_some());
    }

    #[test]
    fn a_clock_earlier_than_a_stamp_holds_until_it_catches_up_without_panicking() {
        let (_dir, mut store, run, question) = wake_fixture();
        // A wake recorded at 1_000_000; the clock reads earlier, then recovers.
        store
            .set_wake_outcome_at(&question.id, InputOutcome::Submitted, 1_000_000)
            .unwrap();
        store.enqueue_owner_prompt(&run.id, "req-1", "go").unwrap();
        for now in [0, 1, 999_999, 1_000_000, 1_000_000 + DELIVERY_SETTLE_MS - 1] {
            assert!(store.input_settling(&run.id, now), "marker held at {now}");
            assert!(store.next_deliverable(&run.id, now).is_none(), "{now}");
        }
        assert!(!store.input_settling(&run.id, 1_000_000 + DELIVERY_SETTLE_MS));
        // A later outcome stamped with an earlier time does not panic or underflow.
        store
            .set_wake_outcome_at(&question.id, InputOutcome::DeliveryUnknown, 10)
            .unwrap();
        assert_eq!(store.wake_marker(&run.id), Some(10));
        assert!(store.input_settling(&run.id, 5));
        assert!(!store.input_settling(&run.id, 10 + DELIVERY_SETTLE_MS));
    }

    #[test]
    fn a_submitted_prompt_stops_holding_at_the_observation_bound() {
        let (_dir, mut store, run, _question) = wake_fixture();
        store.enqueue_owner_prompt(&run.id, "req-1", "a").unwrap();
        store.claim_delivery(&run.id, "req-1").unwrap();
        store
            .settle_delivery(&run.id, "req-1", DeliveryState::Submitted, "typed")
            .unwrap();
        let at = 5_000_000;
        store.data.deliveries[0].updated_ms = at;
        assert_eq!(DELIVERY_OBSERVE_MS, 60_000);
        // A clock reversal reads as age 0: it holds and cannot underflow.
        for now in [0, at - 1, at, at + DELIVERY_OBSERVE_MS - 100] {
            assert!(store.data.prompt_in_flight(&run.id, now), "{now}");
            assert!(store.input_settling(&run.id, now), "{now}");
        }
        for now in [
            at + DELIVERY_OBSERVE_MS,
            at + DELIVERY_OBSERVE_MS + 1,
            at + 10 * DELIVERY_OBSERVE_MS,
        ] {
            assert!(!store.data.prompt_in_flight(&run.id, now), "{now}");
            assert!(!store.input_settling(&run.id, now), "{now}");
        }
        // The delivery itself is untouched by the hold ageing out.
        assert_eq!(store.data.deliveries[0].state, DeliveryState::Submitted);
        // Typing never ages out: Submitting still holds.
        store.data.deliveries[0].state = DeliveryState::Submitting;
        assert!(store
            .data
            .prompt_in_flight(&run.id, at + 10 * DELIVERY_OBSERVE_MS));
        assert_eq!(
            store.data.typing_hold(&run.id),
            Some(InputHold::OwnerPrompt)
        );
        // Interrupt's hold (typing only) is unaffected for Submitted at any age.
        store.data.deliveries[0].state = DeliveryState::Submitted;
        assert_eq!(store.data.typing_hold(&run.id), None);
    }

    #[test]
    fn a_clock_earlier_than_a_deliverys_updated_ms_keeps_the_prompt_in_flight() {
        let (_dir, mut store, run, _question) = wake_fixture();
        store.enqueue_owner_prompt(&run.id, "req-1", "a").unwrap();
        store.enqueue_owner_prompt(&run.id, "req-2", "b").unwrap();
        store.claim_delivery(&run.id, "req-1").unwrap();
        store
            .settle_delivery(&run.id, "req-1", DeliveryState::Submitted, "typed")
            .unwrap();
        store
            .settle_delivery(&run.id, "req-1", DeliveryState::Delivered, "seen")
            .unwrap();
        store.data.deliveries[0].updated_ms = 5_000_000;
        for now in [0, 4_999_999, 5_000_000, 5_000_000 + DELIVERY_SETTLE_MS - 1] {
            assert!(store.data.prompt_in_flight(&run.id, now), "{now}");
            assert!(store.input_settling(&run.id, now), "{now}");
            assert!(store.next_deliverable(&run.id, now).is_none(), "{now}");
        }
        assert!(!store
            .data
            .prompt_in_flight(&run.id, 5_000_000 + DELIVERY_SETTLE_MS));
        assert!(store
            .next_deliverable(&run.id, 5_000_000 + DELIVERY_SETTLE_MS)
            .is_some());
        // An edit hold stamped in the future holds until the clock reaches it.
        store.data.deliveries[0].state = DeliveryState::Delivered;
        store.data.deliveries[0].updated_ms = 0;
        store.data.delivery_edits.insert(
            "req-2".into(),
            DeliveryEdit {
                revision: 1,
                edited_ms: 0,
                hold_until_ms: 9_000_000,
                original_hash: String::new(),
            },
        );
        assert!(store.next_deliverable(&run.id, 8_999_999).is_none());
        assert!(store.next_deliverable(&run.id, 9_000_000).is_some());
    }

    #[test]
    fn a_recent_edit_hold_is_checked_before_the_saved_answer_wait_note() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "claude", "/tmp", "test").unwrap();
        store.enqueue_owner_prompt(&run.id, "req", "go").unwrap();
        let queued = store.waiting_head(&run.id).unwrap().detail;
        let now = 1_000_000;
        let question = store.ask_question(&run.id, "Which?", &[]).unwrap();
        store
            .set_wake_outcome_at(&question.id, InputOutcome::Submitted, now - 1_000)
            .unwrap();
        store.data.delivery_edits.insert(
            "req".into(),
            DeliveryEdit {
                revision: 1,
                edited_ms: now - 500,
                hold_until_ms: now + 1_500,
                original_hash: String::new(),
            },
        );
        // Both holds apply, but the edit hold is the cause: no wake note.
        store.note_saved_answer_wait(&run.id, now);
        assert_eq!(store.waiting_head(&run.id).unwrap().detail, queued);
        // Once the edit hold has passed, the wake is what is holding it.
        store.note_saved_answer_wait(&run.id, now + 1_500);
        assert_eq!(
            store.waiting_head(&run.id).unwrap().detail,
            InputHold::SavedAnswer.reason()
        );
    }

    #[test]
    fn typing_and_settling_holds_are_one_rule_per_run() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "claude", "/tmp", "test").unwrap();
        let other = store.create_run(&ws.id, "claude", "/tmp", "other").unwrap();
        store.enqueue_owner_prompt(&run.id, "req", "go").unwrap();
        let now = 1_000_000;
        let hold = |store: &Store| {
            (
                store.data.typing_hold(&run.id),
                store.settling_hold(&run.id, now),
            )
        };
        assert_eq!(hold(&store), (None, None));
        // Owner prompt: typing only while Submitting; settling until delivered + window.
        let steps = [
            (DeliveryState::Submitting, Some(InputHold::OwnerPrompt)),
            (DeliveryState::Submitted, None),
            (DeliveryState::Delivered, None),
        ];
        for (state, typing) in steps {
            store.data.deliveries[0].state = state;
            store.data.deliveries[0].updated_ms = now - 1_000;
            assert_eq!(
                hold(&store),
                (typing, Some(InputHold::OwnerPrompt)),
                "{state:?}"
            );
        }
        store.data.deliveries[0].updated_ms = now - DELIVERY_SETTLE_MS;
        assert_eq!(hold(&store), (None, None), "delivered and settled");
        // Saved-answer wake: typing only while Sending; settling within the window after.
        let question = store.ask_question(&run.id, "Which?", &[]).unwrap();
        store.data.questions[0].wake_outcome = Some(InputOutcome::Sending);
        assert_eq!(
            hold(&store),
            (Some(InputHold::SavedAnswer), Some(InputHold::SavedAnswer))
        );
        store.data.questions[0].wake_outcome = None;
        store
            .set_wake_outcome_at(&question.id, InputOutcome::Submitted, now - 1_000)
            .unwrap();
        assert_eq!(hold(&store), (None, Some(InputHold::SavedAnswer)));
        store
            .set_wake_outcome_at(
                &question.id,
                InputOutcome::Submitted,
                now - DELIVERY_SETTLE_MS,
            )
            .unwrap();
        assert_eq!(hold(&store), (None, None));
        assert_eq!(store.settling_hold(&other.id, now), None);
        assert!(!store.input_settling(&other.id, now));
    }

    #[test]
    fn a_wake_that_never_happened_does_not_hold_the_queue_but_an_errored_send_does() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "claude", "/tmp", "test").unwrap();
        let question = store.ask_question(&run.id, "Which?", &[]).unwrap();
        store.enqueue_owner_prompt(&run.id, "req", "go").unwrap();
        assert!(store.next_deliverable(&run.id, 1_000_000).is_some());
        // A send that returned an error may still have typed.
        store
            .set_wake_outcome_at(&question.id, InputOutcome::DeliveryUnknown, 1_000_000)
            .unwrap();
        assert!(store.next_deliverable(&run.id, 1_000_000).is_none());
        assert!(store
            .next_deliverable(&run.id, 1_000_000 + DELIVERY_SETTLE_MS - 1)
            .is_none());
        assert!(store
            .next_deliverable(&run.id, 1_000_000 + DELIVERY_SETTLE_MS)
            .is_some());
    }

    fn wake_fixture() -> (tempfile::TempDir, Store, Run, Question) {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "claude", "/tmp", "test").unwrap();
        let question = store.ask_question(&run.id, "Which?", &[]).unwrap();
        (dir, store, run, question)
    }

    #[test]
    fn each_wake_outcome_that_may_have_typed_stamps_the_marker_when_it_is_recorded() {
        for outcome in [
            InputOutcome::Sending,
            InputOutcome::Submitted,
            InputOutcome::DeliveryUnknown,
        ] {
            let (_dir, mut store, run, question) = wake_fixture();
            assert_eq!(store.wake_marker(&run.id), None);
            store
                .set_wake_outcome_at(&question.id, outcome, 5_000)
                .unwrap();
            assert_eq!(store.wake_marker(&run.id), Some(5_000), "{outcome:?}");
        }
        // The stamp follows the moment the outcome is recorded, so a slow send
        // that returns long after the claim is still covered.
        let (_dir, mut store, run, question) = wake_fixture();
        store
            .set_wake_outcome_at(&question.id, InputOutcome::Sending, 1_000)
            .unwrap();
        store
            .set_wake_outcome_at(&question.id, InputOutcome::Submitted, 31_000)
            .unwrap();
        assert_eq!(store.wake_marker(&run.id), Some(31_000));
    }

    /// Make the next save fail by putting a directory where the temp file goes.
    fn break_saves(path: &std::path::Path) -> std::path::PathBuf {
        let tmp = path.with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        tmp
    }

    #[test]
    fn a_failed_save_of_the_sending_claim_rolls_back_and_stamps_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut store = Store::open(&path).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "claude", "/tmp", "test").unwrap();
        let question = store.ask_question(&run.id, "Which?", &[]).unwrap();
        let tmp = break_saves(&path);
        assert!(store
            .set_wake_outcome_at(&question.id, InputOutcome::Sending, 5_000)
            .is_err());
        assert_eq!(store.wake_marker(&run.id), None, "no marker without a save");
        assert_eq!(store.question(&question.id).unwrap().wake_outcome, None);
        assert!(!store.data.wake_sending(&run.id), "nothing was typed");
        assert!(store.data.typing_hold(&run.id).is_none() && !store.input_settling(&run.id, 5_000));
        // The claim is free to be made again once saving works.
        std::fs::remove_dir(&tmp).unwrap();
        store
            .set_wake_outcome_at(&question.id, InputOutcome::Sending, 6_000)
            .unwrap();
        assert_eq!(store.wake_marker(&run.id), Some(6_000));
    }

    #[test]
    fn a_failed_save_after_the_send_keeps_the_outcome_so_the_run_is_not_held_until_restart() {
        for outcome in [InputOutcome::Submitted, InputOutcome::DeliveryUnknown] {
            let dir = tempfile::tempdir().unwrap();
            let path = state_path(dir.path());
            let mut store = Store::open(&path).unwrap();
            let project = store.create_project("P").unwrap();
            let ws = store.create_workstream(&project.id, "W").unwrap();
            let run = store.create_run(&ws.id, "claude", "/tmp", "test").unwrap();
            let question = store.ask_question(&run.id, "Which?", &[]).unwrap();
            store.enqueue_owner_prompt(&run.id, "req-1", "go").unwrap();
            store
                .set_wake_outcome_at(&question.id, InputOutcome::Sending, 6_000)
                .unwrap();
            let tmp = break_saves(&path);
            assert!(
                store
                    .set_wake_outcome_at(&question.id, outcome, 9_000)
                    .is_err(),
                "{outcome:?}: the error still reaches the caller"
            );
            assert_eq!(
                store.question(&question.id).unwrap().wake_outcome,
                Some(outcome),
                "{outcome:?}: kept in memory, not rolled back to Sending"
            );
            assert_eq!(store.wake_marker(&run.id), Some(9_000), "{outcome:?}");
            // Typed and settling: Exit, auto-close and the next prompt wait out the window.
            assert!(store.input_settling(&run.id, 9_000 + DELIVERY_SETTLE_MS - 1));
            assert!(store
                .next_deliverable(&run.id, 9_000 + DELIVERY_SETTLE_MS - 1)
                .is_none());
            // Interrupt is free at once, and everything is free after the window.
            assert!(store.data.typing_hold(&run.id).is_none(), "{outcome:?}");
            assert!(!store.data.wake_sending(&run.id), "{outcome:?}");
            assert!(!store.input_settling(&run.id, 9_000 + DELIVERY_SETTLE_MS));
            assert!(store
                .next_deliverable(&run.id, 9_000 + DELIVERY_SETTLE_MS)
                .is_some());
            // The next successful save persists the kept outcome.
            std::fs::remove_dir(&tmp).unwrap();
            store.create_project("Q").unwrap();
            let reopened = Store::open(&path).unwrap();
            assert_eq!(
                reopened.question(&question.id).unwrap().wake_outcome,
                Some(outcome),
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn a_wake_outcome_whose_disk_copy_is_still_sending_restarts_as_delivery_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut store = Store::open(&path).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "claude", "/tmp", "test").unwrap();
        let question = store.ask_question(&run.id, "Which?", &[]).unwrap();
        store
            .set_wake_outcome_at(&question.id, InputOutcome::Sending, 6_000)
            .unwrap();
        let tmp = break_saves(&path);
        assert!(store
            .set_wake_outcome_at(&question.id, InputOutcome::Submitted, 9_000)
            .is_err());
        // The text is already in the pane, so memory keeps the outcome and the
        // marker even though the save failed.
        assert_eq!(
            store.question(&question.id).unwrap().wake_outcome,
            Some(InputOutcome::Submitted),
            "kept in memory after the failed save"
        );
        assert_eq!(store.wake_marker(&run.id), Some(9_000));
        std::fs::remove_dir(&tmp).unwrap();
        let reopened = Store::open(&path).unwrap();
        assert_eq!(
            reopened.question(&question.id).unwrap().wake_outcome,
            Some(InputOutcome::DeliveryUnknown),
            "disk held Sending; a restart is conservative"
        );
    }

    #[test]
    fn markers_older_than_the_settle_window_are_pruned_when_an_outcome_is_recorded() {
        let (_dir, mut store, run, question) = wake_fixture();
        let other = store
            .create_run(&run.workstream_id, "claude", "/tmp", "other")
            .unwrap();
        let other_question = store.ask_question(&other.id, "Which?", &[]).unwrap();
        store
            .set_wake_outcome_at(&question.id, InputOutcome::Submitted, 1_000)
            .unwrap();
        store
            .set_wake_outcome_at(&other_question.id, InputOutcome::Submitted, 1_000 + 3_000)
            .unwrap();
        assert_eq!(
            store.wake_marker(&run.id),
            Some(1_000),
            "still inside the window"
        );
        store
            .set_wake_outcome_at(
                &other_question.id,
                InputOutcome::DeliveryUnknown,
                1_000 + DELIVERY_SETTLE_MS,
            )
            .unwrap();
        assert_eq!(store.wake_marker(&run.id), None, "pruned");
        assert!(store.wake_marker(&other.id).is_some());
    }

    #[test]
    fn failed_input_intents_roll_back_and_can_be_retried_after_storage_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut store = Store::open(&path).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "claude", "/tmp", "test").unwrap();
        store
            .update_run(&run.id, |r| r.awaiting_owner = Some("trust_folder".into()))
            .unwrap();
        let question = store.ask_question(&run.id, "Which?", &[]).unwrap();
        let tmp = path.with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        assert!(store
            .begin_trust_decision(&run.id, "request", true)
            .is_err());
        assert!(store.data.runs[0].trust_decision.is_none());
        assert!(store
            .set_wake_outcome(&question.id, InputOutcome::Sending)
            .is_err());
        assert!(store.question(&question.id).unwrap().wake_outcome.is_none());
        std::fs::remove_dir(tmp).unwrap();
        store.create_project("unrelated later save").unwrap();
        let disk: StateData = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(disk.runs[0].trust_decision.is_none());
        assert!(disk.questions[0].wake_outcome.is_none());
        store
            .begin_trust_decision(&run.id, "request", true)
            .unwrap();
        store
            .set_wake_outcome(&question.id, InputOutcome::Sending)
            .unwrap();
    }

    #[test]
    fn observed_input_result_is_monotonic_and_agrees_with_the_requested_choice() {
        let mut outcome = InputOutcome::Sending;
        outcome.observed(false);
        assert_eq!(outcome, InputOutcome::Conflicted);
        outcome.submitted(true);
        assert_eq!(outcome, InputOutcome::Conflicted);
        let mut outcome = InputOutcome::Sending;
        outcome.observed(true);
        outcome.submitted(false);
        assert_eq!(outcome, InputOutcome::Confirmed);
    }

    #[test]
    fn a_pinned_session_survives_missing_observations_and_rejects_replacements() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        let mut run = store.create_run(&w.id, "codex", "/tmp", "test").unwrap();
        assert!(run.pin_session(Some("first".into())));
        assert!(run.pin_session(None));
        assert!(!run.pin_session(Some("replacement".into())));
        assert_eq!(run.agent_session.as_deref(), Some("first"));
    }

    #[test]
    fn interrupted_native_input_recovers_as_unknown_without_losing_its_request_id() {
        for outcome in [InputOutcome::Sending, InputOutcome::Submitted] {
            let dir = tempfile::tempdir().unwrap();
            let path = state_path(dir.path());
            let mut store = Store::open(&path).unwrap();
            let p = store.create_project("P").unwrap();
            let w = store.create_workstream(&p.id, "W").unwrap();
            let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
            store
                .update_run(&run.id, |r| r.awaiting_owner = Some("trust_folder".into()))
                .unwrap();
            store
                .begin_trust_decision(&run.id, "interrupted-request", true)
                .unwrap();
            store
                .update_run(&run.id, |r| {
                    r.trust_decision.as_mut().unwrap().outcome = outcome
                })
                .unwrap();
            let q = store.ask_question(&run.id, "Which?", &[]).unwrap();
            store
                .set_wake_outcome(&q.id, InputOutcome::Sending)
                .unwrap();
            drop(store);
            for _ in 0..2 {
                let store = Store::open(&path).unwrap();
                let r = &store.data.runs[0];
                assert_eq!(r.status, RunStatus::Unknown);
                assert!(r.awaiting_owner.is_none());
                let decision = r.trust_decision.as_ref().unwrap();
                assert_eq!(decision.request_id, "interrupted-request");
                assert_eq!(decision.outcome, InputOutcome::DeliveryUnknown);
                assert_eq!(
                    store.question(&q.id).unwrap().wake_outcome,
                    Some(InputOutcome::DeliveryUnknown)
                );
            }
        }
    }

    #[test]
    fn persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("  Alpha ").unwrap();
        assert_eq!(p.name, "Alpha");
        let w = s.create_workstream(&p.id, "feature").unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.data.projects, vec![p]);
        assert_eq!(s.data.workstreams, vec![w]);
    }

    #[test]
    fn interrupted_launch_becomes_unknown_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("A").unwrap();
        let w = s.create_workstream(&p.id, "w").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        assert_eq!(r.status, RunStatus::Launching);
        assert!(s.create_run("ws_nope", "claude", "/tmp", "demo").is_err());
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.data.runs[0].id, r.id);
        assert_eq!(s.data.runs[0].status, RunStatus::Unknown);
        assert!(s.data.runs[0].detail.contains("unknown"));
    }

    #[test]
    fn restart_stops_a_launch_from_waiting_on_the_owner() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("A").unwrap();
        let w = s.create_workstream(&p.id, "w").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        s.update_run(&r.id, |r| r.awaiting_owner = Some("trust_folder".into()))
            .unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.data.runs[0].status, RunStatus::Unknown);
        assert_eq!(s.data.runs[0].awaiting_owner, None);
    }

    #[test]
    fn question_lifecycle_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("A").unwrap();
        let w = s.create_workstream(&p.id, "w").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        assert!(s.ask_question("run_nope", "q?", &[]).is_err());
        assert!(s.ask_question(&r.id, "  ", &[]).is_err());
        let q = s
            .ask_question(&r.id, "Which?", &["a".into(), "b".into()])
            .unwrap();
        assert_eq!(q.status, QuestionStatus::Waiting);
        assert!(s.answer_question("q_nope", "a").is_err());
        let saved = s.answer_question(&q.id, "a").unwrap();
        assert_eq!(saved.status, QuestionStatus::AnswerSaved);
        // A repeat keeps the first answer.
        let again = s.answer_question(&q.id, "b").unwrap();
        assert_eq!(again.answer.as_deref(), Some("a"));
        drop(s);
        let mut s = Store::open(&path).unwrap();
        assert_eq!(
            s.question(&q.id).unwrap().status,
            QuestionStatus::AnswerSaved
        );
        let done = s.confirm_delivery(&q.id).unwrap();
        assert_eq!(done.status, QuestionStatus::Delivered);
        assert_eq!(done.answer.as_deref(), Some("a"));
    }

    #[test]
    fn failed_question_saves_restore_memory_and_retry_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        let q = s.ask_question(&r.id, "Which?", &[]).unwrap();
        let tmp = path.with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        assert!(s.answer_question(&q.id, "A").is_err());
        assert_eq!(s.question(&q.id).unwrap().status, QuestionStatus::Waiting);
        assert_eq!(s.question(&q.id).unwrap().answer, None);
        assert_eq!(s.question(&q.id).unwrap().answered_ms, None);
        std::fs::remove_dir(&tmp).unwrap();
        s.answer_question(&q.id, "B").unwrap();
        let reopened = Store::open(&path).unwrap();
        assert_eq!(
            reopened.question(&q.id).unwrap().answer.as_deref(),
            Some("B")
        );
        std::fs::create_dir(&tmp).unwrap();
        assert!(s.confirm_delivery(&q.id).is_err());
        assert_eq!(
            s.question(&q.id).unwrap().status,
            QuestionStatus::AnswerSaved
        );
        std::fs::remove_dir(&tmp).unwrap();
        s.confirm_delivery(&q.id).unwrap();
        let reopened = Store::open(&path).unwrap();
        assert_eq!(
            reopened.question(&q.id).unwrap().status,
            QuestionStatus::Delivered
        );
    }

    #[test]
    fn failed_delivery_save_restores_saved_answer_and_retry_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        let q = s.ask_question(&r.id, "Which?", &[]).unwrap();
        s.answer_question(&q.id, "A").unwrap();
        let tmp = path.with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        assert!(s.confirm_delivery(&q.id).is_err());
        assert_eq!(
            s.question(&q.id).unwrap().status,
            QuestionStatus::AnswerSaved
        );
        std::fs::remove_dir(&tmp).unwrap();
        s.confirm_delivery(&q.id).unwrap();
        assert_eq!(
            Store::open(&path).unwrap().question(&q.id).unwrap().status,
            QuestionStatus::Delivered
        );
    }

    #[test]
    fn idle_remote_checkpoint_does_not_write_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        s.checkpoint_remote_sync("host:spoke", Some(7), &["q1".into()])
            .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        s.checkpoint_remote_sync("host:spoke", Some(7), &["q1".into()])
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(s
            .checkpoint_remote_sync("host:spoke", Some(8), &[])
            .is_err());
        assert_eq!(s.data.remote_sync_cursors["host:spoke"], 7);
    }

    #[test]
    fn failed_run_cannot_ask() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(state_path(dir.path())).unwrap();
        let p = s.create_project("A").unwrap();
        let w = s.create_workstream(&p.id, "w").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        s.update_run(&r.id, |r| r.status = RunStatus::Failed)
            .unwrap();
        assert!(s.ask_question(&r.id, "hi", &[]).is_err());
    }

    #[test]
    fn rejects_bad_input() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(state_path(dir.path())).unwrap();
        assert!(s.create_project("   ").is_err());
        assert!(s.create_workstream("prj_missing", "x").is_err());
        assert!(s.data.projects.is_empty() && s.data.workstreams.is_empty());
    }

    #[test]
    fn corrupt_state_is_an_error_not_a_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        std::fs::write(&path, b"{nope").unwrap();
        assert!(Store::open(&path).is_err());
    }
    #[test]
    fn workspace_journal_changes_roll_back_when_the_state_cannot_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut store = Store::open(&path).unwrap();
        let key = WorkspaceKey {
            project_id: "p".into(),
            workstream_id: "w".into(),
            host: "local".into(),
            target: crate::herdr::HerdrTarget::tui("demo"),
        };
        let intent = |token: &str| WorkspaceIntent {
            key: key.clone(),
            request_id: "r".into(),
            token: token.into(),
            started_ms: 1,
            outcome_unknown: false,
        };
        store.journal_workspace_create(intent("one")).unwrap();
        // A directory in the way of the temporary file makes every save fail.
        let tmp = path.with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        assert!(store.journal_workspace_create(intent("two")).is_err());
        assert_eq!(store.workspace_intent(&key).unwrap().token, "one");
        assert!(store.mark_workspace_outcome_unknown(&key).is_err());
        assert!(!store.workspace_intent(&key).unwrap().outcome_unknown);
        assert!(store.bind_workspace(&key, "w9", "one").is_err());
        assert!(store.workspace_binding(&key).is_none());
        assert!(store.workspace_intent(&key).is_some(), "the journal stays");
        assert!(store.clear_workspace_intent(&key).is_err());
        assert!(store.workspace_intent(&key).is_some());
        std::fs::remove_dir(tmp).unwrap();
        store.bind_workspace(&key, "w9", "one").unwrap();
        assert!(store.workspace_intent(&key).is_none());
    }

    #[test]
    fn explicit_rebind_allows_replacement_herdr_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut store = Store::open(&path).unwrap();
        store.upsert_host("remote", "example").unwrap();
        store.set_host_pin("remote", Some("original")).unwrap();
        let mut status = crate::host::LinkStatus {
            herdr_target: Some(crate::herdr::HerdrTarget::tui("original")),
            state: crate::host::HostState::Connected,
            detail: String::new(),
            spoke_id: Some("original".into()),
            herdr_session: Some("original".into()),
            last_seen_ms: Some(1),
            down_since_ms: None,
            outage: 0,
            dismissed_outage: None,
        };
        store.set_host_status("remote", &status).unwrap();
        let original = status.herdr_target.clone();
        status.herdr_session = Some("replacement".into());
        status.herdr_target = Some(crate::herdr::HerdrTarget::tui("replacement"));
        store.set_host_status("remote", &status).unwrap();
        assert_eq!(store.data.hosts[0].herdr_target, original);
        let tmp = path.with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        assert!(store.set_host_pin("remote", Some("replacement")).is_err());
        assert_eq!(store.data.hosts[0].herdr_target, original);
        std::fs::remove_dir(tmp).unwrap();
        store.set_host_pin("remote", Some("replacement")).unwrap();
        status.spoke_id = Some("replacement".into());
        store.set_host_status("remote", &status).unwrap();
        let reopened = Store::open(path).unwrap();
        assert_eq!(reopened.data.hosts[0].herdr_target, status.herdr_target);
        assert!(reopened
            .ledger_events()
            .unwrap()
            .iter()
            .any(|e| e.kind == "host_rebound"));
    }

    #[test]
    fn target_migration_is_once_only_and_never_guesses_an_unbound_remote() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut store = Store::open(&path).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let local = store
            .create_run(&ws.id, "claude", "/tmp", "recorded")
            .unwrap();
        store.upsert_host("remote", "example").unwrap();
        let unknown = store
            .create_run_on("remote", &ws.id, "claude", "/tmp", "remote-recorded")
            .unwrap();
        store
            .set_host_pin("remote", Some("recorded-spoke"))
            .unwrap();
        let bound = store
            .create_run_on("remote", &ws.id, "claude", "/tmp", "remote-recorded")
            .unwrap();
        let mut legacy = serde_json::to_value(&store.data).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("herdr_targets_migrated");
        for run in legacy["runs"].as_array_mut().unwrap() {
            run.as_object_mut().unwrap().remove("herdr_target");
        }
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let mut migrated = Store::open(&path).unwrap();
        let target = |id: &str| {
            migrated
                .data
                .runs
                .iter()
                .find(|r| r.id == id)
                .unwrap()
                .herdr_target
                .clone()
        };
        assert_eq!(
            target(&local.id),
            Some(crate::herdr::HerdrTarget::tui("recorded"))
        );
        assert_eq!(
            target(&bound.id),
            Some(crate::herdr::HerdrTarget::tui("remote-recorded"))
        );
        assert_eq!(target(&unknown.id), None);
        migrated
            .update_run(&local.id, |run| run.herdr_target = None)
            .unwrap();
        let reopened = Store::open(&path).unwrap();
        assert!(
            reopened
                .data
                .runs
                .iter()
                .find(|r| r.id == local.id)
                .unwrap()
                .herdr_target
                .is_none(),
            "missing pins after migration must stay uncertain"
        );
        assert!(reopened.data.herdr_targets_migrated);
    }
}

#[cfg(test)]
mod slug_tests {
    use super::*;

    #[test]
    fn migration_is_deterministic_and_persisted_without_changing_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(&path, serde_json::to_vec(&serde_json::json!({
            "projects":[{"id":"p2","name":"Café !","created_ms":2},{"id":"p1","name":"Café !","created_ms":1}],
            "workstreams":[{"id":"w2","project_id":"p1","name":"!!!","created_ms":1},{"id":"w1","project_id":"p1","name":"!!!","created_ms":1}]
        })).unwrap()).unwrap();
        let store = Store::open(&path).unwrap();
        assert_eq!(store.data.projects[0].slug, "cafe-2");
        assert_eq!(store.data.projects[1].slug, "cafe");
        assert_eq!(store.data.projects[0].name, "Café !");
        assert_eq!(store.data.workstreams[0].slug, "workstream-2");
        assert_eq!(
            store.resolve_workstream("cafe/workstream").unwrap().id,
            "w1"
        );
        let saved = std::fs::read(&path).unwrap();
        let reopened = Store::open(&path).unwrap();
        assert_eq!(store.data.projects, reopened.data.projects);
        assert_eq!(saved, std::fs::read(&path).unwrap());
    }

    #[test]
    fn legacy_records_without_timestamps_keep_insertion_order_through_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        // Actual 0.1.0 shape: neither creation timestamps nor slugs existed.
        // Random IDs intentionally sort opposite to durable insertion order.
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "projects":[{"id":"prj_z","name":"Café"},{"id":"prj_a","name":"Café"}],
                "workstreams":[
                    {"id":"ws_z","project_id":"prj_z","name":"Task"},
                    {"id":"ws_a","project_id":"prj_z","name":"Task"},
                    {"id":"ws_other","project_id":"prj_a","name":"Task"}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let migrated = Store::open(&path).unwrap();
        assert_eq!(migrated.resolve_project("cafe").unwrap().id, "prj_z");
        assert_eq!(migrated.resolve_project("cafe-2").unwrap().id, "prj_a");
        assert_eq!(migrated.resolve_workstream("cafe/task").unwrap().id, "ws_z");
        assert_eq!(
            migrated.resolve_workstream("cafe/task-2").unwrap().id,
            "ws_a"
        );
        assert_eq!(
            migrated.resolve_workstream("cafe-2/task").unwrap().id,
            "ws_other"
        );
        let saved = std::fs::read(&path).unwrap();
        let mut reopened = Store::open(&path).unwrap();
        assert_eq!(migrated.data.projects, reopened.data.projects);
        assert_eq!(migrated.data.workstreams, reopened.data.workstreams);
        assert_eq!(saved, std::fs::read(&path).unwrap());
        assert_eq!(reopened.create_project("Café").unwrap().slug, "cafe-3");
        assert_eq!(
            reopened.create_workstream("prj_z", "Task").unwrap().slug,
            "task-3"
        );
    }

    #[test]
    fn creation_editing_scopes_tombstones_and_exact_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("Café").unwrap();
        let q = s.create_project("Café").unwrap();
        assert_eq!(q.slug, "cafe-2");
        assert!(s.create_project_with_slug("Other", Some("cafe")).is_err());
        for bad in [
            "",
            "UPPER",
            "a--b",
            "-a",
            "a-",
            "café",
            "a/b",
            &"a".repeat(41),
        ] {
            assert!(
                s.create_project_with_slug("Other", Some(bad)).is_err(),
                "{bad}"
            );
        }
        let w = s
            .create_workstream_with_slug(&p.id, "First", Some("task"))
            .unwrap();
        assert!(s
            .create_workstream_with_slug(&p.id, "Second", Some("task"))
            .is_err());
        assert!(s
            .create_workstream_with_slug(&q.id, "Other", Some("task"))
            .is_ok());
        s.edit_project(&p.id, "New name", &p.slug).unwrap();
        assert_eq!(s.resolve_project("cafe").unwrap().name, "New name");
        s.edit_workstream(&w.id, "New task", "new-task").unwrap();
        assert!(s.resolve_workstream("cafe/task").is_err());
        assert!(s.resolve_workstream("new-task").is_err());
        assert_eq!(s.resolve_workstream("cafe/new-task").unwrap().id, w.id);
        s.data.project_slug_tombstones.insert("retired".into());
        s.data
            .workstream_slug_tombstones
            .entry(p.id.clone())
            .or_default()
            .insert("retired".into());
        assert!(s
            .create_project_with_slug("Retired", Some("retired"))
            .is_err());
        assert_eq!(s.create_project("Retired").unwrap().slug, "retired-2");
        assert!(s
            .create_workstream_with_slug(&p.id, "Retired", Some("retired"))
            .is_err());
        assert_eq!(
            s.create_workstream(&p.id, "Retired").unwrap().slug,
            "retired-2"
        );
        let long = s.create_project(&"a".repeat(100)).unwrap();
        let long2 = s.create_project(&"a".repeat(100)).unwrap();
        assert_eq!(long.slug.len(), 40);
        assert_eq!(long2.slug.len(), 40);
        assert!(long2.slug.ends_with("-2"));
        // Corrupt/ambiguous references never choose a closest or first match.
        let mut duplicate = s.data.projects[0].clone();
        duplicate.id = "duplicate".into();
        s.data.projects.push(duplicate);
        assert!(s.resolve_project("cafe").is_err());
    }

    #[test]
    fn failed_edit_does_not_leave_memory_or_disk_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("Project").unwrap();
        let w = s.create_workstream(&p.id, "Work").unwrap();
        let old = s.data.clone();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(s.edit_project(&p.id, "Changed", "changed").is_err());
        assert!(s.edit_workstream(&w.id, "Changed", "changed").is_err());
        assert_eq!(s.data, old);
    }
}

#[cfg(test)]
mod durability_tests {
    use super::*;

    #[test]
    fn a_real_directory_sync_error_after_the_rename_keeps_the_change_and_reports_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = Store::open(path.clone()).unwrap();
        store.create_project("Before").unwrap();
        assert_eq!(store.storage_warning(), None);
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            store.create_project("Kept").unwrap();
        }
        assert_eq!(store.data.projects.len(), 2, "memory keeps the change");
        assert_eq!(store.committed.projects.len(), 2, "committed is updated");
        let warning = store.storage_warning().expect("durability status is set");
        assert!(warning.contains("Durability not confirmed"), "{warning}");
        assert!(warning.contains("directory sync failed"), "{warning}");
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(
            !on_disk.contains("Durability not confirmed"),
            "not persisted"
        );
        assert_eq!(
            Store::open(path).unwrap().data.projects.len(),
            2,
            "survives restart"
        );
        store.create_project("Cleared").unwrap();
        assert_eq!(
            store.storage_warning(),
            None,
            "a later synced save clears it"
        );
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EINVAL);
            store.create_project("Tolerated").unwrap();
        }
        assert_eq!(store.data.projects.len(), 4);
        assert_eq!(store.storage_warning(), None);
    }

    #[test]
    fn a_failure_before_the_rename_still_rolls_back_memory() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        store.create_project("Before").unwrap();
        std::fs::create_dir(dir.path().join("state.json.tmp")).unwrap();
        store.create_project("Lost").unwrap_err();
        assert_eq!(store.data.projects.len(), 1, "memory must roll back");
        assert_eq!(store.storage_warning(), None);
    }
    #[test]
    fn a_leftover_world_readable_temp_file_ends_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = Store::open(path.clone()).unwrap();
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, "old").unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
        store.create_project("Private").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        assert!(!tmp.exists(), "the temp file was renamed over the state");
    }

    #[test]
    fn a_failed_rename_leaves_the_fixed_temp_file_behind() {
        // Pinned as it is today: the state writer never removes its temp file.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = Store::open(path.clone()).unwrap();
        store.create_project("Before").unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        store.create_project("Lost").unwrap_err();
        assert!(path.with_extension("json.tmp").is_file());
        assert_eq!(store.data.projects.len(), 1, "memory rolled back");
    }

    fn remote_fixture() -> (tempfile::TempDir, PathBuf, Store, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = Store::open(path.clone()).unwrap();
        let project = store.create_project("P").unwrap();
        let workstream = store.create_workstream(&project.id, "W").unwrap();
        let run = store
            .create_run(&workstream.id, "claude", "/tmp", "demo")
            .unwrap();
        store
            .update_run(&run.id, |r| {
                r.host = "linux".into();
                r.spoke_id = Some("spoke".into());
                r.pane_id = Some("pane".into());
                r.terminal_id = Some("terminal".into());
            })
            .unwrap();
        (dir, path, store, run.id)
    }

    fn remote_status(
        run_id: &str,
        id: &str,
        message: &str,
        pinned: bool,
    ) -> crate::remote_mcp::RemoteEvent {
        crate::remote_mcp::RemoteEvent {
            sequence: 1,
            id: id.into(),
            run_id: run_id.into(),
            emitted_ms: 1,
            instance: pinned.then(|| crate::remote_mcp::RemoteInstance {
                pane_id: "pane".into(),
                terminal_id: "terminal".into(),
                agent_session: Some("pinned conversation".into()),
            }),
            payload: crate::remote_mcp::RemotePayload::Status {
                parts: None,
                message: message.into(),
                completed: false,
                completion_outcome: None,
                ticket_gate: None,
            },
        }
    }

    fn parts(next: &str, blocked: &str) -> Option<Box<StatusParts>> {
        Some(Box::new(StatusParts {
            doing: None,
            next: Some(next.into()),
            blocked: Some(blocked.into()),
            blocked_since_ms: None,
        }))
    }

    #[test]
    fn a_blocker_is_open_only_while_the_latest_report_is_mid_run() {
        let (_dir, _path, mut store, run) = remote_fixture();
        let mut report = |completed, outcome, parts| {
            store.report_status_with_gate(&run, "Working", completed, outcome, None, parts)
        };

        let blocked = report(false, None, parts("None.", " needs a token ")).unwrap();
        assert_eq!(blocked.open_blocker(), Some("needs a token"));
        assert_eq!(blocked.status_parts.unwrap().next, None);

        let since = blocked.reported_ms;
        std::thread::sleep(std::time::Duration::from_millis(2));
        let repeated = report(false, None, parts("test", "needs a token")).unwrap();
        assert_eq!(repeated.status_parts.unwrap().blocked_since_ms, since);
        let changed = report(false, None, parts("test", "needs a review")).unwrap();
        assert_eq!(
            changed.status_parts.unwrap().blocked_since_ms,
            changed.reported_ms
        );

        let unblocked = report(false, None, parts("test", "No")).unwrap();
        assert_eq!(unblocked.open_blocker(), None);
        assert_eq!(report(false, None, None).unwrap().status_parts, None);
        report(false, None, parts("test", "needs a token")).unwrap();
        store.update_run(&run, |r| r.begin_process(1)).unwrap();
        assert_eq!(store.data.runs[0].open_blocker(), None);
        let mut report = |completed, outcome, parts| {
            store.report_status_with_gate(&run, "Working", completed, outcome, None, parts)
        };

        let finished = report(
            true,
            Some(CompletionOutcome::Blocked),
            parts("none", "no access"),
        )
        .unwrap();
        assert_eq!(finished.open_blocker(), None);
        assert!(finished.completion_needs_attention());

        let long = "x".repeat(MAX_STATUS_PART + 1);
        assert!(report(false, None, parts("test", &long)).is_err());
    }

    #[test]
    fn a_spoke_report_carries_its_parts_and_invalid_ones_drop_alone() {
        let (_dir, _path, mut store, run) = remote_fixture();
        for (id, blocked, expected) in [
            (
                "event-1",
                "needs a token".to_string(),
                Some("needs a token"),
            ),
            ("event-2", "x".repeat(MAX_STATUS_PART + 1), None),
        ] {
            let mut event = remote_status(&run, id, "Working", true);
            if let crate::remote_mcp::RemotePayload::Status { parts: sent, .. } = &mut event.payload
            {
                *sent = parts("none", &blocked);
            }
            store
                .apply_remote_event("linux", "spoke", "demo", &event)
                .unwrap();
            assert_eq!(store.data.runs[0].open_blocker(), expected);
        }
    }

    #[test]
    fn a_failed_save_rolls_back_a_remote_event_and_a_retry_persists() {
        let (dir, path, mut store, run) = remote_fixture();
        let before = store.data.clone();
        let jam = dir.path().join("state.json.tmp");
        std::fs::create_dir(&jam).unwrap();
        let event = remote_status(&run, "event-1", "Working", true);
        store
            .apply_remote_event("linux", "spoke", "demo", &event)
            .unwrap_err();
        assert_eq!(store.data, before, "the event and its receipt roll back");
        std::fs::remove_dir(&jam).unwrap();
        store
            .apply_remote_event("linux", "spoke", "demo", &event)
            .unwrap();
        let reopened = Store::open(path).unwrap();
        assert!(reopened.remote_event_seen("spoke", "event-1"));
        assert_eq!(
            reopened.data.runs[0].agent_session.as_deref(),
            Some("pinned conversation")
        );
    }

    #[test]
    fn a_ticket_gate_is_recorded_on_a_map_ticket_run_and_refused_elsewhere() {
        let (_dir, _path, mut store, run) = remote_fixture();
        let gate = TicketGate {
            gate: TicketGateKind::Fix,
            round: 2,
            issues_found: 3,
        };
        let before = store.data.clone();
        let error = store
            .report_status_with_gate(&run, "Fixing", false, None, Some(gate), None)
            .unwrap_err();
        assert_eq!(error.to_string(), TICKET_GATE_NOT_A_TICKET_RUN);
        assert_eq!(store.data, before, "a refused gate writes nothing");

        let workstream = store.data.runs[0].workstream_id.clone();
        store
            .update_run(&run, |r| {
                r.source_preview = Some(map_ticket_preview(&workstream))
            })
            .unwrap();
        for bad in [(0, 1), (100, 1), (1, 10_000)] {
            let before = store.data.clone();
            let error = store
                .report_status_with_gate(
                    &run,
                    "Fixing",
                    false,
                    None,
                    Some(TicketGate {
                        round: bad.0,
                        issues_found: bad.1,
                        ..gate
                    }),
                    None,
                )
                .unwrap_err();
            assert_eq!(error.to_string(), TICKET_GATE_REFUSAL);
            assert_eq!(store.data, before);
        }
        let recorded = store
            .report_status_with_gate(&run, "Fixing", false, None, Some(gate), None)
            .unwrap();
        assert_eq!(recorded.ticket_gate, Some(gate));
        let later = store.report_status(&run, "Still going").unwrap();
        assert_eq!(
            later.ticket_gate,
            Some(gate),
            "progress keeps the last gate"
        );
    }

    #[test]
    fn a_ticket_gate_writes_one_ledger_event_per_change_with_counts_only() {
        let (_dir, _path, mut store, run) = remote_fixture();
        let workstream = store.data.runs[0].workstream_id.clone();
        store
            .update_run(&run, |r| {
                r.source_preview = Some(map_ticket_preview(&workstream))
            })
            .unwrap();
        let report = |store: &mut Store, gate: TicketGateKind, issues: u32| {
            let before = store.data.clone();
            store
                .report_status_with_gate(
                    &run,
                    "Secret progress text",
                    false,
                    None,
                    Some(TicketGate {
                        gate,
                        round: 1,
                        issues_found: issues,
                    }),
                    None,
                )
                .unwrap();
            crate::ledger::changes(&before, &store.data)
                .into_iter()
                .filter(|e| e.kind == "ticket_gate")
                .collect::<Vec<_>>()
        };
        let first = report(&mut store, TicketGateKind::Review, 5);
        assert_eq!(first.len(), 1);
        assert_eq!(
            first[0].outcome.as_deref(),
            Some("m:7:review:round 1:issues 5")
        );
        assert!(
            report(&mut store, TicketGateKind::Review, 5).is_empty(),
            "an identical report is not repeated"
        );
        assert_eq!(report(&mut store, TicketGateKind::Pass, 0).len(), 1);
    }

    #[test]
    fn a_remote_ticket_gate_applies_to_a_ticket_run_and_is_dropped_for_another() {
        let gate = TicketGate {
            gate: TicketGateKind::PassWithMinors,
            round: 1,
            issues_found: 4,
        };
        let with_gate = |run: &str, id: &str| {
            let mut event = remote_status(run, id, "Reviewed", true);
            if let crate::remote_mcp::RemotePayload::Status { ticket_gate, .. } = &mut event.payload
            {
                *ticket_gate = Some(gate);
            }
            event
        };
        let (_dir, _path, mut store, run) = remote_fixture();
        store
            .apply_remote_event("linux", "spoke", "demo", &with_gate(&run, "e1"))
            .unwrap();
        assert_eq!(store.data.runs[0].ticket_gate, None, "not a ticket run");
        assert_eq!(
            store.data.runs[0].reported_status.as_deref(),
            Some("Reviewed"),
            "the status itself is kept"
        );
        let workstream = store.data.runs[0].workstream_id.clone();
        store
            .update_run(&run, |r| {
                r.source_preview = Some(map_ticket_preview(&workstream))
            })
            .unwrap();
        let mut later = with_gate(&run, "e2");
        later.emitted_ms = 5;
        later.sequence = 2;
        store
            .apply_remote_event("linux", "spoke", "demo", &later)
            .unwrap();
        assert_eq!(store.data.runs[0].ticket_gate, Some(gate));
    }

    #[test]
    fn a_remote_event_that_fails_after_mutating_is_rolled_back() {
        // Audit: apply_remote_event restores on any error, not only a save error.
        let (_dir, _path, mut store, run) = remote_fixture();
        let before = store.data.clone();
        let event = remote_status(&run, "event-2", "   ", true);
        store
            .apply_remote_event("linux", "spoke", "demo", &event)
            .unwrap_err();
        assert_eq!(store.data, before, "the pinned conversation rolls back");
        assert!(!store.remote_event_seen("spoke", "event-2"));
    }

    #[test]
    fn a_failed_report_save_rolls_back_the_completion() {
        let (dir, _path, mut store, run) = remote_fixture();
        let before = store.data.clone();
        std::fs::create_dir(dir.path().join("state.json.tmp")).unwrap();
        store.report_completion(&run, "Done", true).unwrap_err();
        assert_eq!(store.data, before);
    }
}
