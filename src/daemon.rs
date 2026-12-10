//! Hub daemon: owns `state.json` and the Herdr observer, and serves a
//! line-delimited JSON protocol on a Unix socket (mode 0600).

use crate::herdr::NewTab;
use crate::herdr::{is_trust_dialog, trust_keys, HerdrClient, HerdrError, HerdrTarget, Pane};
use crate::host::{Herdr, HostState, Link, RemoteConfig};
use crate::spoke::{tab_from, Outcome};
use crate::state::DeliveryState;
use crate::state::LOCAL_HOST;
use crate::state::{
    InputOutcome, Priority, Project, Question, QuestionStatus, Run, RunStatus, Store, Workstream,
    FIRST_PROMPT_TIMEOUT,
};
use crate::verify::{matching_instance, unchecked, verify, Verification};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

/// The owner-selected values checked together before recording a launch.
struct LaunchSelection<'a> {
    cwd: &'a str,
    cli: &'a str,
    host: &'a str,
    agent_kind: crate::state::AgentKind,
}

enum TerminalAbsence {
    Gone,
    GoneOrExitedShell,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    AuthenticationStatus {
        host_id: String,
        #[serde(default)]
        force: bool,
    },
    ConfirmAuthentication {
        confirmation_id: String,
    },
    AuthenticationConfirmationStatus {
        confirmation_id: String,
    },
    Diagnostics {
        host_id: String,
    },
    Continuations {
        run_id: String,
    },
    PreviewContinuation {
        run_id: String,
        action: crate::continuation::Action,
    },
    ContinueRun {
        request_id: String,
        expected: Box<crate::continuation::Preview>,
    },
    ContinuationStatus {
        request_id: String,
    },
    /// Owner-directed single-ticket bridge; the run-scoped MCP exposes no such tool.
    Wayfinder {
        map: String,
        ticket: u32,
        request_id: String,
    },
    Planning,
    SetDefaultWorkstream {
        project_id: String,
        workstream_id: String,
    },
    RegisterMap {
        map_id: Option<String>,
        project_id: String,
        host: String,
        path: String,
        workstream_id: Option<String>,
    },
    ReleaseRetiredTicket {
        map_id: String,
        ticket: u32,
        registration_revision: u64,
    },
    RefreshMap {
        map_id: String,
    },
    PreviewMapLifecycle {
        map_id: String,
        action: crate::planning::MapAction,
    },
    ApplyMapLifecycle {
        map_id: String,
        action: crate::planning::MapAction,
        registration_revision: u64,
    },
    PrepareMapDecision {
        map_id: String,
        ticket: u32,
        authority: crate::planning::DecisionAuthority,
        revision: String,
        request_id: String,
        answer: String,
    },
    MapDecisionStatus {
        map_id: String,
        ticket: u32,
        request_id: String,
    },
    ResolveMapDecision {
        map_id: String,
        ticket: u32,
        authority: crate::planning::DecisionAuthority,
        revision: String,
        request_id: String,
        answer: String,
    },
    PreviewSource {
        request: crate::planning::SourceRequest,
        options: crate::planning::SourceOptions,
    },
    PreviewSourceBatch {
        map_id: String,
        tickets: Vec<crate::planning::BatchTicket>,
        options: crate::planning::SourceOptions,
    },
    RederiveBatchRow {
        expected: Box<crate::planning::SourcePreview>,
        ticket_digest: String,
    },
    LaunchSource {
        request_id: String,
        expected: Box<crate::planning::SourcePreview>,
    },
    SourceLaunchStatus {
        request_id: String,
    },
    Artifacts,
    AttachArtifact {
        scope: crate::artifacts::AttachmentScope,
        reference: Option<crate::artifacts::ArtifactReference>,
        artifact_id: Option<String>,
        group: Option<crate::artifacts::ArtifactGroup>,
        #[serde(default)]
        title: String,
    },
    SetArtifactType {
        artifact_id: String,
        owner_override: Option<crate::artifacts::ArtifactType>,
    },
    PreviewArtifactMap {
        artifact_id: String,
        project_id: String,
    },
    RegisterArtifactMap {
        artifact_id: String,
        project_id: String,
        checkout: String,
        path: String,
    },
    DetachArtifact {
        attachment_id: String,
        expected_revision: u64,
    },
    /// Open (or reuse) an owned local Markview session for a file artifact.
    OpenMarkview {
        artifact_id: String,
        #[serde(default)]
        review: bool,
    },
    StopMarkview {
        session_id: String,
    },
    ReportPush {
        run_id: String,
        report_id: String,
        repository: String,
        reference: String,
        sha: Option<String>,
    },
    ReportArtifact {
        #[serde(default, rename = "type")]
        declared_type: Option<crate::artifacts::ArtifactType>,
        #[serde(default)]
        type_detection: Option<crate::artifacts::ArtifactDetection>,
        run_id: String,
        report_id: String,
        reference: crate::artifacts::ArtifactReference,
        group: Option<crate::artifacts::ArtifactGroup>,
        #[serde(default)]
        title: String,
        #[serde(default)]
        handoff: bool,
    },
    AcknowledgeArtifact {
        attention_id: String,
    },
    /// Take an item out of the attention queue; it stays in its workstream's Needs you.
    AckAttention {
        item_id: String,
        version: u64,
    },
    WatchRepository {
        project_id: String,
        repository: String,
        owner_login: String,
        enabled: bool,
    },
    RefreshGitHub,
    Ledger {
        workstream_id: Option<String>,
    },
    WorkstreamHistory {
        workstream_id: String,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        report_day: Option<u64>,
    },
    DeleteLedgerEvent {
        event_id: String,
    },
    Overview,
    CreateProject {
        name: String,
        #[serde(default)]
        slug: Option<String>,
    },
    CreateWorkstream {
        project_id: String,
        name: String,
        #[serde(default)]
        slug: Option<String>,
    },
    EditProject {
        project_id: String,
        name: String,
        slug: String,
    },
    EditWorkstream {
        workstream_id: String,
        name: String,
        slug: String,
    },
    ResolveReference {
        reference: String,
    },
    SetProjectPriority {
        project_id: String,
        priority: Priority,
    },
    SetWorkstreamPriority {
        workstream_id: String,
        priority: Priority,
    },
    MoveProject {
        project_id: String,
        direction: crate::state::Direction,
    },
    MoveWorkstream {
        workstream_id: String,
        direction: crate::state::Direction,
    },
    ConfigureProject {
        project_id: String,
        default_host: Option<String>,
        checkouts: std::collections::BTreeMap<String, String>,
    },
    SaveWorkflow {
        project_id: String,
        workflow_id: Option<String>,
        fields: crate::workflow::WorkflowFields,
    },
    PreviewWorkflow {
        workstream_id: String,
        options: crate::workflow::LaunchOptions,
    },
    WorkflowLaunchStatus {
        request_id: String,
    },
    LaunchWorkflow {
        request_id: String,
        workstream_id: String,
        options: crate::workflow::LaunchOptions,
        expected: Box<crate::workflow::EffectiveLaunch>,
    },
    Panes,
    DismissHostWarning {
        outage_id: String,
    },
    /// Launch a Claude Code run into a workstream.
    LaunchRun {
        #[serde(default)]
        agent_kind: Option<crate::state::AgentKind>,
        workstream_id: String,
        /// Explicit owner override; empty uses the owning project's checkout
        /// for the selected host.
        #[serde(default)]
        cwd: String,
        #[serde(default)]
        cli: Option<String>,
        #[serde(default)]
        prompt: Option<String>,
        #[serde(default)]
        host: Option<String>,
    },
    PreviewDeletion {
        target: crate::deletion::Target,
    },
    DeleteRecords {
        expected: Box<crate::deletion::Preview>,
        confirmation: String,
    },
    SetScopeArchived {
        scope: crate::lifecycle::Scope,
        archived: bool,
        #[serde(default)]
        anyway: bool,
    },
    ObserveMcpClient {
        hello: crate::run_controls::ClientHello,
    },
    DismissExitedApproval {
        run_id: String,
        expected_exited_ms: u64,
    },
    ConfirmControlRunning {
        run_id: String,
        request_id: String,
        expected: crate::run_controls::Identity,
    },
    RunControls {
        run_id: String,
    },
    KeepAutoCloseOpen {
        run_id: String,
        expected_started_ms: u64,
    },
    CloseAutoCloseNow {
        run_id: String,
        expected_started_ms: u64,
    },
    ControlRun {
        run_id: String,
        request_id: String,
        action: crate::run_controls::Action,
        expected: crate::run_controls::Identity,
    },
    ArchiveRun {
        run_id: String,
        #[serde(default)]
        anyway: bool,
    },
    /// Archive a run whose process cannot be verified, after the owner
    /// acknowledged that it may still be running. Changes records only.
    ArchiveRunUnverified {
        run_id: String,
    },
    /// The scope form of [`Request::ArchiveRunUnverified`].
    ArchiveScopeUnverified {
        scope: crate::lifecycle::Scope,
        /// The owner's separate Archive anyway for the scope's other runs.
        #[serde(default)]
        anyway: bool,
    },
    RestoreRun {
        run_id: String,
    },
    NameRun {
        run_id: String,
        agent_kind: crate::state::AgentKind,
        custom_name: Option<String>,
    },
    RunSummariesV1 {
        #[serde(flatten)]
        filter: crate::run_list::RunFilter,
        cursor: Option<String>,
        limit: Option<usize>,
    },
    RunSummaryV1 {
        run_id: String,
    },
    RunDetailV1 {
        run_id: String,
    },
    AcknowledgeUncertainInput {
        run_id: String,
        expected: Vec<String>,
    },
    /// The run's owner prompts and whether the owner may send another.
    OwnerPrompts {
        run_id: String,
    },
    /// Queue one owner prompt. The origin is always `owner`; no request can name another.
    QueueOwnerPrompt {
        run_id: String,
        request_id: String,
        content: String,
    },
    /// Replace the text of a queued owner prompt; a new revision under the same request ID.
    EditOwnerPrompt {
        run_id: String,
        request_id: String,
        content: String,
    },
    /// Drop a queued owner prompt, or dismiss an unknown one.
    DropOwnerPrompt {
        run_id: String,
        request_id: String,
    },
    DecideTrust {
        run_id: String,
        request_id: String,
        allow: bool,
    },
    /// Adopt an already running Claude Code pane into a workstream.
    AdoptPane {
        #[serde(default)]
        agent_kind: Option<crate::state::AgentKind>,
        workstream_id: String,
        pane_id: String,
    },
    /// Focus a run's pane in Herdr, only while the pane is still verified.
    FocusRun {
        run_id: String,
    },
    /// Agent, via its run-scoped MCP server: report status.
    ReportStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completion_outcome: Option<crate::state::CompletionOutcome>,
        #[serde(default)]
        completed: bool,
        run_id: String,
        message: String,
    },
    /// Agent: save a structured question for the owner.
    AskQuestion {
        run_id: String,
        text: String,
        #[serde(default)]
        choices: Vec<String>,
    },
    AskQuestionBatch {
        run_id: String,
        request_id: String,
        questions: Vec<crate::state::BatchQuestionInput>,
    },
    GetQuestionBatch {
        run_id: String,
        batch_id: String,
    },
    AnswerQuestionBatch {
        batch_id: String,
        submission: crate::state::BatchSubmission,
    },
    /// Agent: wait up to `wait_ms` for the owner's answer, then report the
    /// question as it stands.
    WaitAnswer {
        run_id: String,
        question_id: String,
        wait_ms: u64,
    },
    /// Agent: the answer reached the agent, so delivery is confirmed.
    AckDelivery {
        run_id: String,
        question_id: String,
    },
    /// Owner: every question, newest first.
    Questions,
    /// Owner: answer a question.
    AnswerQuestion {
        question_id: String,
        answer: String,
    },
    /// Owner: close a question on a run with verified terminal absence.
    DismissQuestion {
        question_id: String,
    },
    /// Owner: close every open question of a batch together, under the same
    /// verified terminal absence as a single dismissal.
    DismissQuestionBatch {
        batch_id: String,
    },
    /// Owner: every host and its state.
    Settings,
    SaveSettings {
        revision: u64,
        config: crate::settings::Config,
    },
    Hosts,
    /// Owner: dismiss a host's warning for its current outage.
    DismissHost {
        host_id: String,
        outage: u64,
    },
    /// Owner: bind only the displayed replacement spoke, verified again on a fresh connection.
    RebindHost {
        host_id: String,
        spoke_id: String,
    },
}

/// A host as shown to the owner.
#[derive(Debug, Serialize, Deserialize)]
pub struct HostView {
    pub id: String,
    pub local: bool,
    pub target: Option<String>,
    pub state: HostState,
    pub detail: String,
    pub spoke_id: Option<String>,
    pub herdr_session: String,
    pub herdr_target: Option<crate::herdr::HerdrTarget>,
    pub last_seen_ms: Option<u64>,
    pub down_since_ms: Option<u64>,
    pub outage: u64,
    /// Runs on this host whose controls are off while it is down.
    pub affected_runs: usize,
    /// True while the owner should be told: down, and not dismissed.
    pub warning: bool,
}

const SPOKE_NOT_CHECKED: &str = "not checked: spoke unreachable";

/// A run with its live verification, as shown to the owner.
#[derive(Debug, Serialize, Deserialize)]
pub struct RunView {
    /// Time a detail snapshot verified this run's native presence or absence.
    /// Compact cursor records omit this per-observation metadata.
    pub observation_ms: Option<u64>,
    pub exit_claim_attention: bool,
    #[serde(flatten)]
    pub run: Run,
    pub verification: Verification,
    /// Only present while the fresh pane and exact native dialog are verified.
    pub trust_request_id: Option<String>,
    pub native_blocked: bool,
    /// Present while the run's target or session cannot be verified, so the
    /// owner can archive it without verification.
    #[serde(default)]
    pub stale: Option<Box<StaleNotice>>,
    /// Set while the run was archived without verifying its process, even after
    /// Restore: the process may still be running.
    #[serde(default)]
    pub unverified_archive: Option<Box<crate::state::UnverifiedArchive>>,
    /// Request IDs of owner prompts with unknown, undismissed delivery. No bodies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owner_prompt_unknown: Vec<String>,
    /// Single-run detail only: frozen owner prompts, bodies included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owner_prompts: Vec<crate::state::DeliveryView>,
    /// Single-run detail only: whether the owner may send a prompt, and why not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_control: Option<Box<crate::run_controls::Capability>>,
}

/// Why a run cannot be verified against its recorded Herdr session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaleKind {
    /// The recorded session is not the host's current target.
    TargetChanged,
    /// The recorded session is the current target but Herdr reports `server_not_running`.
    SessionUnreachable,
    /// The remote host's spoke is gone, rebound or disconnected.
    SpokeUnreachable,
}

impl StaleKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::TargetChanged => "target_changed",
            Self::SessionUnreachable => "session_unreachable",
            Self::SpokeUnreachable => "spoke_unreachable",
        }
    }
}

/// A run's workstream id that registry.toml does not hold. Never stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnknownWorkstream {
    pub id: String,
    pub label: String,
    pub runs: usize,
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleNotice {
    pub kind: StaleKind,
    pub recorded_session: String,
    pub current_target: String,
    pub reason: String,
    /// What the read-only evidence says, or why none is taken.
    pub probe: String,
    /// The run still holds a ticket claim; archive keeps it.
    pub holds_claim: bool,
    pub actions: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Response {
    AuthenticationStatus {
        ok: bool,
        authentication: Vec<crate::cli_auth::Observation>,
    },
    AuthenticationRequired {
        ok: bool,
        error: String,
        authentication: crate::cli_auth::Observation,
        preview: crate::workflow::EffectiveLaunch,
        operation: String,
        confirmation_id: Option<String>,
    },
    AuthenticationConfirmationStatus {
        ok: bool,
        authentication: crate::cli_auth::Observation,
        preview: crate::workflow::EffectiveLaunch,
        remaining_seconds: u64,
        operation: String,
        result: Option<serde_json::Value>,
        in_flight: bool,
    },
    AuthenticationResult {
        ok: bool,
        result: serde_json::Value,
    },
    Diagnostics {
        ok: bool,
        diagnostics: crate::doctor::Report,
    },
    Continuations {
        ok: bool,
        continuation: crate::continuation::View,
    },
    ContinuationPreview {
        ok: bool,
        continuation_preview: crate::continuation::Preview,
    },
    Settings {
        ok: bool,
        settings: crate::settings::View,
    },
    RunControls {
        ok: bool,
        controls: crate::run_controls::View,
    },
    OwnerPrompts {
        ok: bool,
        owner_prompts: Vec<crate::state::DeliveryView>,
        send: crate::run_controls::Capability,
    },
    Planning {
        ok: bool,
        planning: crate::planning::PlanningData,
    },
    Map {
        ok: bool,
        map: crate::planning::TrackedMap,
    },
    DecisionStatus {
        ok: bool,
        decision: crate::planning::DecisionStatus,
    },
    MapDecision {
        ok: bool,
        map: Option<crate::planning::TrackedMap>,
        outcome: crate::planning::DecisionOutcome,
    },
    MapLifecyclePreview {
        ok: bool,
        lifecycle_preview: crate::planning::MapLifecyclePreview,
    },
    SourcePreview {
        ok: bool,
        source_preview: crate::planning::SourcePreview,
    },
    SourceBatchPreview {
        ok: bool,
        batch_preview: crate::planning::BatchPreview,
    },
    PushReport {
        ok: bool,
        push_report: crate::provenance::PushReport,
    },
    Artifacts {
        ok: bool,
        artifact_data: crate::artifacts::ArtifactData,
        #[serde(default)]
        map_associations: crate::artifacts::ArtifactMapAssociations,
    },
    ArtifactMapPreview {
        ok: bool,
        project_id: String,
        host: String,
        checkout: String,
        path: String,
    },
    Artifact {
        ok: bool,
        artifact: crate::artifacts::Artifact,
    },
    MarkviewSession {
        ok: bool,
        session: crate::artifacts::MarkviewSession,
        url: String,
        reused: bool,
    },
    DeletionBlocked {
        ok: bool,
        error: String,
        blockers: Vec<crate::deletion::Blocker>,
    },
    DeletionPreview {
        ok: bool,
        deletion_preview: crate::deletion::Preview,
    },
    ScopeLifecycle {
        ok: bool,
        blockers: Vec<crate::lifecycle::ArchiveBlocker>,
        error: Option<String>,
    },
    Done {
        ok: bool,
    },
    LedgerDeleted {
        ok: bool,
    },
    Ledger {
        ok: bool,
        events: Vec<crate::ledger::LedgerEvent>,
        #[serde(default)]
        skipped_records: usize,
    },
    WorkstreamHistory {
        ok: bool,
        history: crate::history::WorkstreamHistory,
    },
    Err {
        ok: bool,
        error: String,
    },
    Overview {
        ok: bool,
        #[serde(default)]
        ledger_error: Option<String>,
        herdr_session: String,
        projects: Vec<Project>,
        workstreams: Vec<Workstream>,
        workflows: Vec<crate::workflow::Workflow>,
        /// Read-only placeholders for runs whose workstream id is missing from
        /// registry.toml: id, display label and run count.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unknown_workstreams: Vec<UnknownWorkstream>,
        #[serde(default)]
        queue_acks: BTreeMap<String, u64>,
        /// Unarchived runs whose target or spoke cannot be verified, by run ID.
        /// Computed from records alone; a recorded session that is current but
        /// not running shows on the run's own detail.
        #[serde(default)]
        stale_runs: BTreeMap<String, StaleNotice>,
        /// Runs archived without verification, by run ID, kept across Restore.
        #[serde(default)]
        unverified_archives: BTreeMap<String, crate::state::UnverifiedArchive>,
    },
    HostWarningDismissed {
        ok: bool,
        outage_id: String,
    },
    WorkflowLaunchStatus {
        ok: bool,
        run: Option<Run>,
    },
    Workflow {
        ok: bool,
        workflow: crate::workflow::Workflow,
    },
    Preview {
        ok: bool,
        preview: crate::workflow::EffectiveLaunch,
    },
    Run {
        ok: bool,
        run: Run,
    },
    RunView {
        ok: bool,
        run: RunView,
    },
    RunSummaryV1 {
        ok: bool,
        version: u8,
        run: crate::run_list::RunSummary,
    },
    RunSummariesV1 {
        ok: bool,
        version: u8,
        runs: Vec<crate::run_list::RunSummary>,
        total: usize,
        next_cursor: Option<String>,
    },
    Project {
        ok: bool,
        project: Project,
    },
    Workstream {
        ok: bool,
        workstream: Workstream,
    },
    Question {
        ok: bool,
        question: Question,
    },
    QuestionBatch {
        ok: bool,
        view: crate::state::QuestionBatchView,
    },
    Questions {
        ok: bool,
        batches: Vec<crate::state::QuestionBatch>,
        questions: Vec<Question>,
    },
    Hosts {
        ok: bool,
        hosts: Vec<HostView>,
    },
    Panes {
        ok: bool,
        herdr_session: String,
        panes: Option<Vec<Pane>>,
        error: Option<HerdrError>,
        outage: Option<crate::state::HostOutage>,
        affected_run_ids: Vec<String>,
        tracked_panes: BTreeMap<String, String>,
    },
}

/// How long Herdr gets to report the started agent as ready.
const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// How long a launch waits for the owner to answer the trust dialog.
const TRUST_WAIT: Duration = Duration::from_secs(600);
const TRUST_POLL: Duration = Duration::from_secs(1);

/// How a launched agent reaches its run-scoped MCP server.
#[derive(Debug, Clone)]
pub struct McpSetup {
    /// The `drover` executable the agent CLI starts as its MCP server.
    pub exe: std::path::PathBuf,
    pub socket: std::path::PathBuf,
    /// Directory for per-run MCP config files.
    pub dir: std::path::PathBuf,
}

#[derive(Clone, Copy)]
enum SourceSweep {
    RefreshMaps,
    ReleaseClaims,
}

type PaneSnapshot = Result<Vec<Pane>, HerdrError>;
struct AuthenticationConfirmation {
    request: serde_json::Value,
    observation: crate::cli_auth::Observation,
    settings: crate::workflow::EffectiveLaunch,
    configuration_revision: u64,
    created: tokio::time::Instant,
    in_flight: bool,
    result: Option<serde_json::Value>,
}

tokio::task_local! {
    /// The admission token a confirmed launch's dispatch may consume. Set around
    /// that dispatch only; any other path has none and so no permit.
    static ADMISSION_TOKEN: u64;
}

/// Admissions waiting to be taken by a dispatch, per exact launch. Identical
/// launches confirmed at the same moment each hold their own admission, and a
/// dispatch consumes the one granted to it (by token), so one cannot overwrite
/// or consume another's.
#[derive(Default)]
struct AuthenticationAdmissions {
    waiting: HashMap<String, Vec<(u64, crate::cli_auth::Observation)>>,
    next_token: u64,
}
impl AuthenticationAdmissions {
    fn grant(&mut self, key: &str, observation: crate::cli_auth::Observation) -> u64 {
        let token = self.next_token;
        self.next_token += 1;
        self.waiting
            .entry(key.to_string())
            .or_default()
            .push((token, observation));
        token
    }
    fn take(&mut self, key: &str, token: u64) -> Option<crate::cli_auth::Observation> {
        let waiting = self.waiting.get_mut(key)?;
        let at = waiting.iter().position(|(granted, _)| *granted == token)?;
        let (_, observation) = waiting.remove(at);
        if waiting.is_empty() {
            self.waiting.remove(key);
        }
        Some(observation)
    }
    /// Drop the admission granted under `token` if nothing took it.
    fn release(&mut self, key: &str, token: u64) {
        if let Some(waiting) = self.waiting.get_mut(key) {
            waiting.retain(|(granted, _)| *granted != token);
            if waiting.is_empty() {
                self.waiting.remove(key);
            }
        }
    }
    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }
}

struct AuthenticationAdmissionGuard<'a> {
    admissions: &'a Mutex<AuthenticationAdmissions>,
    key: String,
    token: u64,
}
impl Drop for AuthenticationAdmissionGuard<'_> {
    fn drop(&mut self) {
        self.admissions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .release(&self.key, self.token);
    }
}

fn github_interval(name: &str, default_ms: u64) -> Duration {
    Duration::from_millis(
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default_ms),
    )
}

/// The result of choosing where a launch's tab goes.
enum Placement {
    /// The workstream's owned, marker-verified workspace.
    Workspace(String),
    /// Today's placement (the session's first workspace), with the reason
    /// grouping does not apply.
    Ungrouped(String),
    /// Nothing is launched; the reason names why.
    Refused(String),
}

fn workspace_identity<'a>(run: &'a Run, id: &'a str) -> crate::host::RequestIdentity<'a> {
    crate::host::RequestIdentity {
        id,
        spoke: run.spoke_id.as_deref(),
        session: &run.herdr_session,
        target: run.herdr_target.as_ref(),
    }
}

/// How long an unknown workspace create is awaited before a new one is allowed.
/// Outermost bound: herdr.rs's 10 s create < host.rs's 20 s spoke call < this
/// 30 s, so a create that is still running is never retried while its own
/// timeouts could still resolve it.
const WORKSPACE_CREATE_SETTLE: Duration = Duration::from_secs(30);
const _: () = assert!(
    crate::herdr::WORKSPACE_CREATE_TIMEOUT.as_millis()
        < crate::host::WORKSPACE_CREATE_TIMEOUT.as_millis()
        && crate::host::WORKSPACE_CREATE_TIMEOUT.as_millis() < WORKSPACE_CREATE_SETTLE.as_millis(),
    "workspace create timeouts must nest: Herdr call < spoke call < settle window"
);

struct Hub {
    authentication: crate::cli_auth::Cache,
    authentication_admissions: Mutex<AuthenticationAdmissions>,
    authentication_confirmations: Mutex<HashMap<String, AuthenticationConfirmation>>,
    store: Arc<Mutex<Store>>,
    client_versions: Mutex<crate::run_controls::VersionRegistry>,
    /// Runtime-only minimum grace: wall-clock corrections cannot cause early input.
    auto_close_graces: Mutex<HashMap<String, (u64, tokio::time::Instant)>>,
    herdr: HerdrClient,
    remotes: Mutex<BTreeMap<String, Arc<Link>>>,
    settings: Mutex<crate::settings::Settings>,
    mcp: McpSetup,
    /// Woken whenever an owner saves an answer.
    answered: tokio::sync::Notify,
    interactions: tokio::sync::Mutex<()>,
    /// Serialises every Herdr workspace lookup, create and rebind.
    workspace_lock: tokio::sync::Mutex<()>,
    host_observations: Mutex<Weak<tokio::sync::OnceCell<PaneSnapshot>>>,
    host_snapshot: Mutex<Option<PaneSnapshot>>,
    github_observations: tokio::sync::Mutex<()>,
    github_session: Arc<Mutex<crate::github::Session>>,
    /// In-memory throttles: last add-time check per repository, last manual refresh.
    github_checked: Mutex<HashMap<String, std::time::Instant>>,
    github_pressed: Mutex<Option<std::time::Instant>>,
    reconcile_retries: Mutex<HashMap<String, (tokio::time::Instant, Duration)>>,
    absences: crate::run_controls::AbsenceTracker,
    source_launches: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    source_observations: MapObservationLocks,
    local_map_reads: Arc<Mutex<HashSet<String>>>,
    active_waits: Mutex<HashMap<String, usize>>,
    resuming_prompts: Mutex<HashSet<String>>,
    /// Questions whose failed wake claim has been logged in this process.
    wake_claim_failures_logged: Mutex<HashSet<String>>,
    history_reader: Arc<tokio::sync::Mutex<crate::history::Reader>>,
}

struct LocalMapRead {
    active: Arc<Mutex<HashSet<String>>>,
    map_id: String,
}

impl Drop for LocalMapRead {
    fn drop(&mut self) {
        self.active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.map_id);
    }
}

/// A detached map's claims were released by the owner, and an archived map is
/// frozen until Restore, so neither raises a claim reminder for its exited runs.
fn claim_attention(data: &crate::state::StateData, run: &Run) -> bool {
    let quiet = matches!(
        run.source_preview.as_ref().map(|p| &p.source),
        Some(crate::planning::RunSource::Map { map_id, .. })
            if data.planning.detached.contains_key(map_id)
                || data
                    .planning
                    .maps
                    .iter()
                    .any(|m| m.id == *map_id && m.archive.is_some())
    );
    !quiet && crate::run_controls::claim_needs_attention(data, run)
}

/// An archived map's source is frozen: nothing writes it until Restore.
fn run_map_archived(data: &crate::state::StateData, run: &Run) -> bool {
    matches!(
        run.source_preview.as_ref().map(|p| &p.source),
        Some(crate::planning::RunSource::Map { map_id, .. })
            if data.planning.maps.iter().any(|m| m.id == *map_id && m.archive.is_some())
    )
}

type MapObservationLocks = Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>;

struct MapObservation<'a> {
    locks: &'a MapObservationLocks,
    id: &'a str,
    gate: Option<Arc<tokio::sync::Mutex<()>>>,
}

impl MapObservation<'_> {
    async fn lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.gate.as_ref().unwrap().lock().await
    }
}

impl Drop for MapObservation<'_> {
    fn drop(&mut self) {
        let mut locks = self.locks.lock().unwrap_or_else(|error| error.into_inner());
        // Release this reference while the registry is locked so concurrent
        // drops can reliably identify the last user.
        drop(self.gate.take());
        if locks
            .get(self.id)
            .is_some_and(|gate| Arc::strong_count(gate) == 1)
        {
            locks.remove(self.id);
        }
    }
}

// Admission lasts only for this bounded readiness task, including cancellation
// or panic. Durable input intent, rather than this set, prevents repeat input.
struct FirstPromptResume {
    hub: Arc<Hub>,
    id: String,
}
impl Drop for FirstPromptResume {
    fn drop(&mut self) {
        self.hub.resuming_prompts.lock().unwrap().remove(&self.id);
    }
}

struct AnswerWait<'a> {
    active: &'a Mutex<HashMap<String, usize>>,
    id: String,
}
impl Drop for AnswerWait<'_> {
    fn drop(&mut self) {
        let mut active = self.active.lock().unwrap();
        if let Some(count) = active.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                active.remove(&self.id);
            }
        }
    }
}

/// A session name no run records, for an endpoint that cannot be resolved.
const UNRESOLVED_SESSION: &str = "\u{0}unresolved-endpoint";

const PROMPT_UNKNOWN: &str = "The send did not report a result; the prompt may have reached the pane and will not be sent again";

/// A remote refusal that proves nothing was typed, as fixed text. Anything
/// else (a lost reply, a timeout, an ambiguous journal entry) is uncertain.
fn nothing_sent(kind: &str) -> Option<String> {
    let reason = match kind {
        "host_unreachable" => "the host was unreachable",
        "identity_mismatch" | "unknown_run" => "the run no longer matches its pane",
        "not_idle" => "the run was no longer idle",
        "snapshot_failed" => "the host's panes could not be read",
        "spoke_unsupported" => "the spoke does not support prompts",
        "not_installed" => "Herdr is not installed",
        "agent_pane_busy" => "the agent pane was busy",
        "line_limit" => "Herdr refused the prompt",
        _ => return None,
    };
    Some(format!("Nothing was sent: {reason}"))
}

/// The most characters of a run's name shown in its Herdr tab label.
const TAB_NAME_CHARS: usize = 48;

/// A character a tab label must not carry: a control character or one of the
/// common Unicode format characters (category Cf) that reorder or hide text.
/// The set is spelled out so no Unicode table crate is needed, and it is not
/// every Cf code point: the soft hyphen, the Arabic letter mark, the Mongolian
/// vowel separator, zero-width characters and directional marks, bidi
/// embeddings, overrides and isolates, the invisible operators and deprecated
/// formatting characters, the byte order mark, the interlinear annotation marks
/// and the tag characters. Not covered: the Arabic number and end-of-ayah marks
/// (U+0600-0605, U+06DD), the Syriac abbreviation mark (U+070F) and similar.
fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{206A}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// The most characters removed after an escape's introducer. Beyond it the
/// sequence is not one the terminal would act on, and removing more could eat
/// the rest of the name.
const MAX_ESCAPE_CHARS: usize = 32;

/// The text without terminal escape sequences, so none of their parameters or
/// payload is left behind as visible text: CSI (`ESC [` or the C1 `U+009B`,
/// parameter and intermediate bytes, then a final byte), the string escapes
/// OSC, DCS, SOS, PM and APC (`ESC ]`, `P`, `X`, `^`, `_` or their C1 forms, up
/// to BEL or ST), and escapes with intermediates such as `ESC ( B`.
///
/// What is not a complete escape is cut off, never swallowed whole:
/// - A truncated or unterminated sequence costs only its introducer and what
///   was valid of it; the text after it stays.
/// - A CSI or intermediate sequence whose parameters run past
///   [`MAX_ESCAPE_CHARS`] loses the introducer and its first
///   [`MAX_ESCAPE_CHARS`] parameter characters, and the rest of the parameters
///   stays as visible text. A string escape with no terminator within that
///   bound loses only its introducer, and its payload stays as text.
/// - A bare two-byte escape with no intermediate (`ESC c`, `ESC 7`, `ESC =`,
///   `ESC M`) loses only the `ESC`; its final character stays as text.
fn without_terminal_escapes(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // The introducer and what kind of sequence it opens.
        let (kind, mut j) = match c {
            '\u{9b}' => ('[', i + 1),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => (']', i + 1),
            '\u{1b}' => match chars.get(i + 1) {
                Some('[') => ('[', i + 2),
                Some(']' | 'P' | 'X' | '^' | '_') => (']', i + 2),
                Some('\u{20}'..='\u{2f}') => ('(', i + 1),
                // A lone ESC, or one before a control or ordinary character.
                _ => ('\u{1b}', i + 1),
            },
            _ => {
                out.push(c);
                i += 1;
                continue;
            }
        };
        let limit = (j + MAX_ESCAPE_CHARS).min(chars.len());
        match kind {
            '[' => {
                while j < limit && ('\u{20}'..='\u{3f}').contains(&chars[j]) {
                    j += 1;
                }
                if j < chars.len() && ('\u{40}'..='\u{7e}').contains(&chars[j]) {
                    j += 1;
                }
            }
            ']' => {
                let end = (j..limit).find_map(|k| match chars[k] {
                    '\u{7}' | '\u{9c}' => Some(k + 1),
                    '\u{1b}' if chars.get(k + 1) == Some(&'\\') => Some(k + 2),
                    _ => None,
                });
                // Without a terminator in range only the introducer goes.
                if let Some(end) = end {
                    j = end;
                }
            }
            '(' => {
                while j < limit && ('\u{20}'..='\u{2f}').contains(&chars[j]) {
                    j += 1;
                }
                if j < chars.len() && ('\u{30}'..='\u{7e}').contains(&chars[j]) {
                    j += 1;
                }
            }
            _ => {}
        }
        i = j;
    }
    out
}

/// The run's name as it is shown in the Drover UI, made safe for a tab label:
/// terminal escape sequences, control and invisible format characters dropped,
/// whitespace collapsed, then at most [`TAB_NAME_CHARS`] characters (cut on a
/// character boundary, marked with an ellipsis). The cut comes last, so what is
/// removed never counts toward the limit.
fn tab_name(run: &Run) -> String {
    let name = without_terminal_escapes(&run.display_name());
    let mut words = name
        .split_whitespace()
        .map(|w| w.chars().filter(|c| !invisible(*c)).collect::<String>())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if words.chars().count() > TAB_NAME_CHARS {
        words = words.chars().take(TAB_NAME_CHARS - 1).collect::<String>() + "\u{2026}";
    }
    if words.is_empty() {
        cli_label(&run.cli).to_string()
    } else {
        words
    }
}

/// The label a new run's launch tab is created with: the friendly name the
/// Drover UI shows, then the immutable run ID in brackets. The ID keeps the
/// label unique (two runs may share a name) so an unconfirmed create can still
/// be found by label; it is recorded in `Run::tab_label` because the name can
/// change afterwards. Renaming a run does not rename a tab that exists.
fn launch_tab_label(run: &Run) -> String {
    format!("{} [{}]", tab_name(run), run.id)
}

/// The label an unconfirmed launch create is looked up by.
fn recorded_launch_tab_label(run: &Run) -> String {
    run.tab_label
        .clone()
        .unwrap_or_else(|| format!("{} {}", run.cli, run.id))
}

fn cli_label(cli: &str) -> &str {
    match cli {
        "claude" => "Claude Code",
        "codex" => "Codex",
        "opencode" => "OpenCode",
        other => other,
    }
}

/// A dropped connection cancels native delivery. Preserve its uncertainty in
/// the live hub as well as on restart, without permitting another send.
struct TrustDelivery<'a> {
    store: &'a Mutex<Store>,
    run_id: &'a str,
}
impl Drop for TrustDelivery<'_> {
    fn drop(&mut self) {
        if let Ok(mut store) = self.store.lock() {
            let sending = store
                .data
                .runs
                .iter()
                .find(|r| r.id == self.run_id)
                .and_then(|r| r.trust_decision.as_ref())
                .is_some_and(|d| d.outcome == InputOutcome::Sending);
            if sending {
                if let Err(e) = store.update_run(self.run_id, |r| {
                    r.trust_decision.as_mut().unwrap().outcome.submitted(false);
                }) {
                    eprintln!("could not preserve interrupted trust delivery: {e:#}");
                }
            }
        }
    }
}

async fn local_trust_keys(screen: &str, cwd: &str, allow: bool) -> Option<Vec<&'static str>> {
    if let Some(keys) = trust_keys(screen, cwd, allow) {
        return Some(keys);
    }
    let cwd = cwd.to_owned();
    let resolved = crate::filesystem_probe(move || Ok(std::fs::canonicalize(cwd)?))
        .await
        .ok()?;
    trust_keys(screen, resolved.to_str()?, allow)
}

#[derive(Debug, PartialEq, Eq)]
enum PaneObservation {
    Observed,
    Unobserved,
    IdentityLost,
}

/// Settles an owner prompt as unknown if its send is cancelled mid-flight.
struct PromptDelivery<'a> {
    store: &'a Mutex<Store>,
    run_id: &'a str,
    request_id: &'a str,
    armed: bool,
}
impl Drop for PromptDelivery<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.store
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .settle_delivery_forced(
                    self.run_id,
                    self.request_id,
                    DeliveryState::Unknown,
                    "The request was interrupted while sending; the prompt may have reached the pane and will not be sent again",
                );
        }
    }
}

struct ControlDelivery<'a> {
    store: &'a Mutex<Store>,
    run_id: &'a str,
    request_id: &'a str,
    armed: bool,
}
impl Drop for ControlDelivery<'_> {
    fn drop(&mut self) {
        if self.armed {
            if let Ok(mut store) = self.store.lock() {
                let _ = store.settle_control(
                    self.run_id,
                    self.request_id,
                    crate::run_controls::Outcome::Uncertain,
                    "Control request was interrupted; reconcile without resending",
                );
            }
        }
    }
}

fn trust_id(run: &Run, screen: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    (
        run.id.as_str(),
        run.herdr_session.as_str(),
        &run.terminal_id,
        screen,
    )
        .hash(&mut hash);
    format!("trust_{:016x}", hash.finish())
}

fn reconciled_session(run: &Run, tab: &NewTab, start: &Outcome, panes: &[Pane]) -> Option<String> {
    let Outcome::Done(Ok(value)) = start else {
        return None;
    };
    let evidence = serde_json::from_value::<Option<Pane>>(value.clone())
        .ok()
        .flatten()?;
    let expected = run
        .agent_session
        .as_ref()
        .or(evidence.agent_session.as_ref())?;
    if evidence.pane_id != tab.pane_id
        || evidence.terminal_id != tab.terminal_id
        || evidence.agent.as_deref() != Some("claude")
        || run.agent_session.as_ref().is_some_and(|pinned| {
            evidence
                .agent_session
                .as_ref()
                .is_some_and(|observed| observed != pinned)
        })
    {
        return None;
    }
    panes
        .iter()
        .any(|pane| {
            pane.pane_id == tab.pane_id
                && pane.terminal_id == tab.terminal_id
                && pane.agent.as_deref() == Some("claude")
                && pane.agent_session.as_ref() == Some(expected)
        })
        .then(|| expected.clone())
}

#[cfg(test)]
thread_local! {
    /// Test seam for `Hub::control_capability`; see there.
    static ENABLE_UNPROVEN_CONTROLS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Hub {
    /// Report why a remote host cannot be used before its Herdr target is
    /// consulted: a host that has never completed a Hello has no target, and
    /// the owner needs the connectivity reason, not "unverified".
    fn ensure_host_connected(&self, host: &str, refusal: &str) -> Result<()> {
        if let Some(link) = self.remotes.lock().unwrap().get(host) {
            if !link.is_connected() {
                anyhow::bail!("{refusal}: {}", link.status().detail);
            }
        }
        Ok(())
    }

    async fn preflight_remote_direct(&self, host: &str, cwd: &str) -> Result<()> {
        if let Some(target) = self.configured_herdr_target(host) {
            target.ensure_supported()?;
        }
        self.ensure_host_connected(
            host,
            &format!("host {host} is not connected, so nothing was launched"),
        )?;
        anyhow::ensure!(
            Path::new(cwd).is_absolute(),
            "working directory must be an absolute path"
        );
        let exists = self
            .herdr_for(host)?
            .directory_exists(cwd)
            .await
            .map_err(|error| anyhow::anyhow!(error.message))?;
        anyhow::ensure!(
            exists,
            "working directory does not exist on host {host}: {cwd}"
        );
        Ok(())
    }

    fn authentication_operation(req: &Request) -> &'static str {
        match req {
            Request::ContinueRun { expected, .. }
                if expected.action == crate::continuation::Action::Resume =>
            {
                "Resume this recorded conversation; no initial task is resent"
            }
            Request::ContinueRun { .. } => "Start a new conversation linked to the previous run",
            Request::LaunchSource { .. } => "Start a source-seeded conversation",
            Request::LaunchWorkflow { .. } => "Start a workflow conversation",
            _ => "Start a new direct conversation",
        }
    }
    fn authentication_scope(req: &Request) -> Option<String> {
        match req {
            Request::LaunchRun { workstream_id, .. } => Some(format!("direct:{workstream_id}")),
            Request::LaunchWorkflow { request_id, .. } => Some(format!("workflow:{request_id}")),
            Request::LaunchSource { request_id, .. } => Some(format!("source:{request_id}")),
            Request::ContinueRun { request_id, .. } => Some(format!("continuation:{request_id}")),
            _ => None,
        }
    }
    fn authentication_key(scope: &str, settings: &crate::workflow::EffectiveLaunch) -> String {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        use std::hash::{Hash, Hasher};
        serde_json::to_vec(settings).unwrap().hash(&mut hasher);
        format!("{scope}:{:016x}", hasher.finish())
    }
    fn take_authentication_admission(
        &self,
        scope: &str,
        settings: &crate::workflow::EffectiveLaunch,
    ) -> Result<()> {
        let key = Self::authentication_key(scope, settings);
        let token = ADMISSION_TOKEN.try_with(|token| *token).ok();
        let admitted = token
            .and_then(|token| {
                self.authentication_admissions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take(&key, token)
            })
            .context(
                "Authentication confirmation is required for this exact launch; preview it first",
            )?;
        anyhow::ensure!(
            admitted.fresh(crate::state::now_ms())
                && !admitted.blocks()
                && admitted.executable.is_some(),
            "Authentication expired or no usable executable was verified; check and preview again"
        );
        anyhow::ensure!(
            self.herdr_for(&settings.host)?.target().as_ref() == Some(&admitted.target),
            "Execution target changed after authentication confirmation; nothing launched"
        );
        if settings.host == LOCAL_HOST {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(admitted.executable.as_ref().unwrap())
                .context("Verified CLI executable is unavailable")?;
            anyhow::ensure!(
                meta.is_file() && meta.permissions().mode() & 0o111 != 0,
                "Verified CLI executable is not usable; nothing launched"
            );
        }
        Ok(())
    }

    fn authentication_launch(
        &self,
        req: &Request,
    ) -> Result<Option<crate::workflow::EffectiveLaunch>> {
        match req {
            Request::LaunchRun {
                agent_kind,
                workstream_id,
                cwd,
                cli,
                prompt,
                host,
            } => self
                .direct_launch(
                    workstream_id,
                    cwd,
                    cli.as_deref(),
                    prompt.as_deref(),
                    host.as_deref(),
                    *agent_kind,
                )
                .map(Some),
            Request::LaunchWorkflow {
                request_id,
                expected,
                ..
            } => {
                if self
                    .store
                    .lock()
                    .unwrap()
                    .workflow_request(request_id)
                    .is_some()
                {
                    return Ok(None);
                }
                Ok(Some(expected.as_ref().clone()))
            }
            Request::LaunchSource {
                request_id,
                expected,
            } => {
                if self
                    .store
                    .lock()
                    .unwrap()
                    .source_request(request_id)
                    .is_some()
                {
                    return Ok(None);
                }
                Ok(Some(expected.settings.clone()))
            }
            Request::ContinueRun {
                request_id,
                expected,
            } => {
                if self
                    .store
                    .lock()
                    .unwrap()
                    .accepted_continuation(request_id, expected)?
                    .is_some()
                {
                    return Ok(None);
                }
                Ok(Some(expected.settings.clone()))
            }
            _ => Ok(None),
        }
    }
    fn direct_launch(
        &self,
        workstream_id: &str,
        cwd: &str,
        cli: Option<&str>,
        prompt: Option<&str>,
        host: Option<&str>,
        agent_kind: Option<crate::state::AgentKind>,
    ) -> Result<crate::workflow::EffectiveLaunch> {
        let store = self.store.lock().unwrap();
        store.data.ensure_active_workstream(workstream_id)?;
        let defaults = &store.data.launch_defaults;
        let project = store
            .data
            .workstreams
            .iter()
            .find(|w| w.id == workstream_id)
            .and_then(|w| store.data.projects.iter().find(|p| p.id == w.project_id))
            .context("unknown project")?;
        let host = host
            .or(project.default_host.as_deref())
            .unwrap_or(&defaults.host);
        let cwd = if cwd.trim().is_empty() {
            project
                .checkouts
                .get(host)
                .map(String::as_str)
                .with_context(|| {
                    format!("project checkout is missing for host {host}; configure it on the project or enter a working directory")
                })?
        } else {
            cwd
        };
        let cli = cli.unwrap_or(&defaults.cli);
        crate::workflow::supported_cli(cli)?;
        let prompt = prompt.unwrap_or_default().trim().to_string();
        anyhow::ensure!(
            prompt.chars().count() <= crate::state::MAX_TASK_PROMPT,
            "task exceeds {} characters",
            crate::state::MAX_TASK_PROMPT
        );
        let final_prompt = if prompt.is_empty() {
            String::new()
        } else if defaults.instructions.is_empty() {
            prompt.clone()
        } else {
            format!("{}\n\n{prompt}", defaults.instructions)
        };
        Ok(crate::workflow::EffectiveLaunch {
            agent_kind: agent_kind.unwrap_or(defaults.agent_kind),
            workstream_id: workstream_id.into(),
            workflow_id: String::new(),
            workflow_revision: 0,
            workflow_name: "Direct launch".into(),
            host: host.into(),
            cwd: cwd.into(),
            cli: cli.into(),
            model: defaults.model_for(cli).cloned(),
            instructions: defaults.instructions.clone(),
            prompt,
            final_prompt,
        })
    }
    async fn authentication_observation(
        &self,
        settings: &crate::workflow::EffectiveLaunch,
        req: Option<&Request>,
        force: bool,
    ) -> Result<crate::cli_auth::Observation> {
        if settings.host != LOCAL_HOST && matches!(req, Some(Request::LaunchRun { .. })) {
            self.preflight_remote_direct(&settings.host, &settings.cwd)
                .await?;
        }
        anyhow::ensure!(
            Path::new(&settings.cwd).is_absolute(),
            "working directory must be an absolute path"
        );
        anyhow::ensure!(
            settings.cwd.len() <= crate::MAX_PATH_BYTES,
            "Authentication checkout exceeds the 4096-byte path limit"
        );
        crate::workflow::supported_cli(&settings.cli)?;
        let endpoint = self.herdr_for(&settings.host)?;
        let target = endpoint
            .target()
            .context("Selected Herdr target is unavailable")?;
        let mut selection = crate::cli_auth::Selection {
            cli: settings.cli.clone(),
            cwd: settings.cwd.clone(),
            model: settings.model.clone(),
            executable: None,
            executable_image: None,
            arguments: Vec::new(),
        };
        if let Some(Request::ContinueRun { expected, .. }) = req {
            if expected.action == crate::continuation::Action::Resume {
                let recorded = self.recorded_run(&expected.run_id)?;
                anyhow::ensure!(
                    recorded.native_session == expected.native_session,
                    "Resume witness changed; preview again"
                );
                let native = recorded
                    .native_session
                    .as_ref()
                    .context("Resume executable is unverified")?;
                let process = native
                    .identity
                    .process
                    .as_ref()
                    .context("Resume process image is unverified")?;
                anyhow::ensure!(
                    process.uid == unsafe { libc::geteuid() }
                        && process.native_kind() == Some("claude"),
                    "Resume execution user or native CLI changed"
                );
                selection.executable = Some(process.executable.clone());
                selection.executable_image = Some(process.image.clone());
                selection.arguments = vec![
                    "--resume".into(),
                    expected
                        .native_session
                        .as_ref()
                        .and_then(|n| n.identity.conversation.clone())
                        .unwrap_or_default(),
                ];
            }
        }
        let observation = match endpoint {
            Herdr::Local(client) => {
                self.authentication
                    .observe(
                        &selection,
                        &settings.host,
                        &target,
                        client.environment_path(),
                        force,
                    )
                    .await
            }
            Herdr::Remote(link) => {
                let unsupported = settings.cli != "claude";
                let fallback = || crate::cli_auth::Observation {
                    status: if unsupported {
                        crate::cli_auth::Status::Unsupported
                    } else {
                        crate::cli_auth::Status::UnableToDetermine
                    },
                    cli: settings.cli.clone(),
                    host: settings.host.clone(),
                    target: target.clone(),
                    context: format!(
                        "Configured remote route; selected checkout {}",
                        settings.cwd
                    ),
                    context_id: crate::random_hex(16),
                    executable: None,
                    observed_ms: crate::state::now_ms(),
                    method: if unsupported {
                        "Not supported on this host".into()
                    } else {
                        "CLI-owned remote Claude status over the selected existing spoke route; no Local fallback".into()
                    },
                    reason: if unsupported {
                        "Not supported on this host".into()
                    } else {
                        "Remote CLI authentication status could not be established within its bounded configured route. No usable executable was verified and nothing was launched".into()
                    },
                    login_command: if unsupported {
                        String::new()
                    } else {
                        crate::cli_auth::login(
                            &settings.cli,
                            Some((&link.cfg.ssh_bin, &link.cfg.target)),
                        )
                    },
                    alternative: false,
                };
                if unsupported {
                    return Ok(fallback());
                }
                if !link.is_connected() {
                    let mut observation = fallback();
                    observation.reason = format!(
                        "host {} is not connected, so nothing was launched; reconnect this host before checking CLI authentication",
                        settings.host
                    );
                    return Ok(observation);
                }
                let mut observed = match link
                    .diagnostic_copy()
                    .authentication(&target, selection, force)
                    .await
                {
                    Ok(value) => value,
                    Err(_) => return Ok(fallback()),
                };
                observed.host = settings.host.clone();
                observed.login_command = crate::cli_auth::login(
                    &settings.cli,
                    Some((&link.cfg.ssh_bin, &link.cfg.target)),
                );
                observed
            }
        };
        Ok(if req.is_some() {
            observation.for_native_launch()
        } else {
            observation
        })
    }
    async fn authentication_status(
        &self,
        host: &str,
        force: bool,
    ) -> Result<Vec<crate::cli_auth::Observation>> {
        let cwd = if host == LOCAL_HOST {
            std::env::current_dir()?.to_string_lossy().into_owned()
        } else {
            self.store
                .lock()
                .unwrap()
                .data
                .projects
                .iter()
                .find_map(|p| p.checkouts.get(host).cloned())
                .unwrap_or_else(|| "/".into())
        };
        let mut results = Vec::new();
        for cli in ["claude", "codex", "opencode"] {
            let settings = crate::workflow::EffectiveLaunch {
                agent_kind: Default::default(),
                workstream_id: String::new(),
                workflow_id: String::new(),
                workflow_revision: 0,
                workflow_name: String::new(),
                host: host.into(),
                cwd: cwd.clone(),
                cli: cli.into(),
                model: None,
                instructions: String::new(),
                prompt: String::new(),
                final_prompt: String::new(),
            };
            results.push(
                self.authentication_observation(&settings, None, force)
                    .await?,
            );
        }
        Ok(results)
    }
    /// Authentication admission precedes every mutation launch family. Durable
    /// receipts are resolved by dispatch before any new probe or confirmation.
    async fn handle(self: &Arc<Self>, req: Request) -> Response {
        let error = |e: anyhow::Error| Response::Err {
            ok: false,
            error: e.to_string(),
        };
        let req = match req {
            Request::Wayfinder {
                map,
                ticket,
                request_id,
            } => {
                if let Err(e) = crate::planning::valid_id(&request_id) {
                    return error(e);
                }
                // Canonical accepted IDs reconcile before today's registry,
                // source, endpoint or authentication can hide their receipt.
                let accepted = self
                    .store
                    .lock()
                    .unwrap()
                    .accepted_wayfinder(&request_id, &map, ticket)
                    .map(|run| run.cloned());
                match accepted {
                    Ok(Some(run)) => return Response::Run { ok: true, run },
                    Err(e) => return error(e),
                    Ok(None) => {}
                }
                let expected = match self.wayfinder_preview(&map, ticket).await {
                    Ok(preview) => preview,
                    Err(e) => return error(e),
                };
                // Store this exact source request in the existing one-use
                // confirmation, never rerun a selector or rebuild it on consent.
                Request::LaunchSource {
                    request_id,
                    expected: Box::new(expected),
                }
            }
            other => other,
        };
        if let Request::ConfirmAuthentication { confirmation_id } = req {
            let pending = {
                let mut all = self.authentication_confirmations.lock().unwrap();
                let Some(value) = all.get_mut(&confirmation_id) else {
                    return error(anyhow::anyhow!(
                        "Authentication confirmation expired; preview the launch again"
                    ));
                };
                if let Some(result) = &value.result {
                    return Response::AuthenticationResult {
                        ok: result["ok"] == true,
                        result: result.clone(),
                    };
                }
                if value.in_flight {
                    return error(anyhow::anyhow!("Launch confirmation is in progress; reconcile its accepted request, never resend"));
                }
                if value.created.elapsed() >= Duration::from_secs(240) {
                    return error(anyhow::anyhow!(
                        "Authentication confirmation expired; preview the launch again"
                    ));
                }
                value.in_flight = true;
                (
                    value.request.clone(),
                    value.observation.clone(),
                    value.settings.clone(),
                    value.configuration_revision,
                )
            };
            let original: Request = match serde_json::from_value(pending.0) {
                Ok(v) => v,
                Err(_) => return error(anyhow::anyhow!("Invalid stored launch preview")),
            };
            let settings = match self.authentication_launch(&original) {
                Ok(Some(v)) => v,
                Ok(None) => {
                    let result = Box::pin(self.dispatch(original, Some(pending.2))).await;
                    return self.finish_authentication(&confirmation_id, result);
                }
                Err(e) => return self.finish_authentication(&confirmation_id, error(e)),
            };
            let observed = match self
                .authentication_observation(&settings, Some(&original), false)
                .await
            {
                Ok(v) => v,
                Err(e) => return self.finish_authentication(&confirmation_id, error(e)),
            };
            if self.settings.lock().unwrap().document.revision != pending.3
                || settings != pending.2
                || observed.context_id != pending.1.context_id
                || observed.executable != pending.1.executable
                || observed.target != pending.1.target
                || !observed.fresh(crate::state::now_ms())
                || observed.blocks()
            {
                return self.finish_authentication(&confirmation_id,error(anyhow::anyhow!("Authentication or execution context changed; preview and check again. Nothing launched")));
            }
            let Some(scope) = Self::authentication_scope(&original) else {
                return self.finish_authentication(
                    &confirmation_id,
                    error(anyhow::anyhow!("Invalid launch admission scope")),
                );
            };
            let key = Self::authentication_key(&scope, &settings);
            let token = self
                .authentication_admissions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .grant(&key, observed);
            let _admission = AuthenticationAdmissionGuard {
                admissions: &self.authentication_admissions,
                key,
                token,
            };
            let result = ADMISSION_TOKEN
                .scope(token, Box::pin(self.dispatch(original, Some(pending.2))))
                .await;
            return self.finish_authentication(&confirmation_id, result);
        }
        if let Request::AuthenticationConfirmationStatus { confirmation_id } = req {
            let values = self.authentication_confirmations.lock().unwrap();
            return match values.get(&confirmation_id){Some(v)=>Response::AuthenticationConfirmationStatus{ok:true,authentication:v.observation.clone(),preview:v.settings.clone(),remaining_seconds:Duration::from_secs(240).saturating_sub(v.created.elapsed()).as_secs(),operation:serde_json::from_value::<Request>(v.request.clone()).map(|req|Self::authentication_operation(&req).to_owned()).unwrap_or_else(|_|"Launch preview unavailable".into()),result:v.result.clone(),in_flight:v.in_flight},None=>error(anyhow::anyhow!("Confirmation no longer exists in this hub. Inspect the Runs view and original accepted request; nothing will be repeated"))};
        }
        let settings = match self.authentication_launch(&req) {
            Ok(v) => v,
            Err(e) => return error(e),
        };
        if let Some(settings) = settings {
            let configuration_revision = self.settings.lock().unwrap().document.revision;
            let observation = match self
                .authentication_observation(&settings, Some(&req), false)
                .await
            {
                Ok(v) => v,
                Err(e) => return error(e),
            };
            if self.settings.lock().unwrap().document.revision != configuration_revision {
                return error(anyhow::anyhow!("Execution configuration changed while checking authentication; preview again. Nothing launched"));
            }
            if observation.blocks() || observation.executable.is_none() {
                return Response::AuthenticationRequired {
                    ok: false,
                    error: observation.reason.clone(),
                    authentication: observation,
                    preview: settings,
                    operation: Self::authentication_operation(&req).into(),
                    confirmation_id: None,
                };
            }
            // A CLI-owned observation cannot establish the environment of an
            // independently running Herdr pane. Do not silently claim parity.
            let id = crate::random_hex(16);
            let mut confirmations = self.authentication_confirmations.lock().unwrap();
            confirmations.retain(|_, v| v.created.elapsed() < Duration::from_secs(240));
            if confirmations.len() >= 128 {
                return error(anyhow::anyhow!(
                    "Too many pending authentication previews; cancel or wait for expiry"
                ));
            }
            confirmations.insert(
                id.clone(),
                AuthenticationConfirmation {
                    request: serde_json::to_value(&req).unwrap(),
                    observation: observation.clone(),
                    settings: settings.clone(),
                    configuration_revision,
                    created: tokio::time::Instant::now(),
                    in_flight: false,
                    result: None,
                },
            );
            return Response::AuthenticationRequired{ok:false,error:format!("{}. The native pane execution environment is not verified against this CLI-owned probe. Review this exact launch and explicitly choose Launch anyway",observation.reason),authentication:observation,preview:settings,operation:Self::authentication_operation(&req).into(),confirmation_id:Some(id)};
        }
        // The composed dispatch state machine is large in debug builds.
        // Keep it out of the enclosing request future's inline storage.
        Box::pin(self.dispatch(req, None)).await
    }
    fn finish_authentication(&self, id: &str, result: Response) -> Response {
        let result = serde_json::to_value(result).unwrap();
        if let Some(value) = self
            .authentication_confirmations
            .lock()
            .unwrap()
            .get_mut(id)
        {
            value.result = Some(result.clone());
            value.in_flight = false;
        }
        Response::AuthenticationResult {
            ok: result["ok"] == true,
            result,
        }
    }

    fn settings_view(&self) -> crate::settings::View {
        let settings = self.settings.lock().unwrap();
        let store = self.store.lock().unwrap();
        settings.view_scoped(&store.data)
    }
    fn diagnostic_inputs(
        &self,
        host: &str,
    ) -> Result<(Option<crate::herdr::HerdrTarget>, Vec<String>)> {
        let store = self.store.lock().unwrap();
        let target = if host == LOCAL_HOST {
            store.data.local_herdr_target.clone()
        } else {
            store
                .data
                .hosts
                .iter()
                .find(|h| h.id == host)
                .with_context(|| format!("unknown host {host}"))?
                .herdr_target
                .clone()
        };
        let paths = store
            .data
            .projects
            .iter()
            .filter(|p| p.archive.is_none())
            .filter_map(|p| p.checkouts.get(host).cloned())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .take(33)
            .collect::<Vec<_>>();
        Ok((target, paths))
    }
    async fn diagnostics_with_timeout(
        &self,
        host: &str,
        budget: Duration,
    ) -> Result<crate::doctor::Report> {
        // Capture before polling the operation. A later settings edit must not
        // relabel a timed-out request with a target it never started checking.
        let revision = self.settings.lock().unwrap().document.revision;
        let (target, checkouts) = self.diagnostic_inputs(host)?;
        match tokio::time::timeout(
            budget,
            self.diagnostics(host, target.clone(), checkouts, revision),
        )
        .await
        {
            Ok(report) => report,
            Err(_) => {
                let mut report = crate::doctor::unavailable(host, target.as_ref(), "Diagnostic request timed out within the 30-second host-route bound; no setup or agent input was attempted. Re-check explicitly.", None);
                for check in &mut report.checks {
                    check.context = "configured host route; request-start target snapshot".into();
                }
                Ok(report)
            }
        }
    }
    async fn diagnostics(
        &self,
        host: &str,
        target: Option<crate::herdr::HerdrTarget>,
        checkouts: Vec<String>,
        revision: u64,
    ) -> Result<crate::doctor::Report> {
        use crate::doctor::{bind, inspect_host, inspect_service_environment, unavailable, Report};
        let link = if host == LOCAL_HOST {
            None
        } else {
            Some(
                self.remotes
                    .lock()
                    .unwrap()
                    .get(host)
                    .with_context(|| format!("unknown host {host}"))?
                    .clone(),
            )
        };
        let remedy = link
            .as_ref()
            .map(|l| crate::doctor::remote_version_remedy(&l.cfg.target, &l.cfg.remote_drover));
        let Some(selected) = target.as_ref() else {
            return Ok(unavailable(host,None,"Stored target is unverified; doctor did not select a different session or Local host",remedy));
        };
        if let Err(error) = selected.ensure_supported() {
            return Ok(unavailable(
                host,
                Some(selected),
                &format!("{error:#}"),
                remedy,
            ));
        }
        let checks = if let Some(link) = &link {
            // The spoke rejects the whole request for more than MAX_CHECKOUTS or
            // any path over MAX_PATH_BYTES; filter and cap here and report each
            // omission as the local path does.
            let over_long = checkouts.iter().any(|p| p.len() > crate::MAX_PATH_BYTES);
            let usable: Vec<String> = checkouts
                .iter()
                .filter(|p| p.len() <= crate::MAX_PATH_BYTES)
                .cloned()
                .collect();
            let omitted = usable.len() > crate::MAX_CHECKOUTS;
            let requested = usable.into_iter().take(crate::MAX_CHECKOUTS).collect();
            match link.diagnostic_copy().diagnostics(selected,requested).await {
                Ok(mut checks)=>{
                    if omitted {
                        let mut limit = crate::doctor::checkout_limit_check();
                        limit.target = Some(selected.clone());
                        checks.push(limit);
                    }
                    if over_long {
                        let mut limit = crate::doctor::checkout_path_length_check();
                        limit.target = Some(selected.clone());
                        checks.push(limit);
                    }
                    checks.push(crate::doctor::connection_observation(true));bind(checks,host,Some(selected),Some(&link.cfg.target))},
                Err(error)=>return Ok(unavailable(host,Some(selected),&format!("{}; remote diagnostics were not established. Older spokes may lack this read-only operation; no Local probe or authentication command was substituted",error.message),remedy)),
            }
        } else {
            if self.herdr.target() != *selected {
                return Ok(unavailable(host,Some(selected),"Configured target differs from this running endpoint; no fallback was attempted",remedy));
            }
            let mut checks = inspect_host(
                &self.herdr,
                vec!["claude".into(), "codex".into(), "opencode".into()],
                checkouts
                    .clone()
                    .into_iter()
                    .map(std::path::PathBuf::from)
                    .collect(),
            )
            .await;
            checks.push(crate::doctor::connection_observation(false));
            let layout = {
                let settings = self.settings.lock().unwrap();
                crate::paths::Layout::for_state(
                    settings.state_dir.clone(),
                    settings.state_dir_flag.clone(),
                )
            };
            checks.extend(inspect_service_environment(&layout, &self.herdr.bin).await);
            bind(checks, host, Some(selected), None)
        };
        let unchanged = self.diagnostic_inputs(host)? == (target.clone(), checkouts)
            && self.settings.lock().unwrap().document.revision == revision
            && link.as_ref().is_none_or(|original| {
                self.remotes
                    .lock()
                    .unwrap()
                    .get(host)
                    .is_some_and(|current| Arc::ptr_eq(original, current))
            });
        if !unchanged {
            return Ok(unavailable(host,target.as_ref(),"Host configuration changed during diagnostics; these observations were discarded. Re-check the selected host.",None));
        }
        Ok(Report::new(checks))
    }

    async fn save_settings(
        &self,
        revision: u64,
        config: crate::settings::Config,
    ) -> Result<crate::settings::View> {
        let _admission = self.interactions.lock().await;
        let mut settings = self.settings.lock().unwrap();
        {
            let store = self.store.lock().unwrap();
            anyhow::ensure!(
                config.project_auto_close.keys().all(|id| store
                    .data
                    .projects
                    .iter()
                    .any(|p| &p.id == id)),
                "auto-close project is unknown"
            );
            anyhow::ensure!(
                config.workstream_auto_close.keys().all(|id| store
                    .data
                    .workstreams
                    .iter()
                    .any(|w| &w.id == id)),
                "auto-close workstream is unknown"
            );
        }
        let previous = settings.effective();
        settings.save(revision, config)?;
        let effective = settings.effective();
        // Restart-only paths never affect the running links. Config persistence
        // is the commit point; applying this validated in-memory selection cannot fail.
        let mut live = effective.clone();
        live.restart = settings.active_restart.clone();
        let mut links = self.remotes.lock().unwrap().clone();
        let removed: Vec<_> = links
            .keys()
            .filter(|id| !live.hosts.contains_key(*id))
            .cloned()
            .collect();
        for id in removed {
            if let Some(link) = links.remove(&id) {
                link.retire();
            }
            self.store
                .lock()
                .unwrap()
                .data
                .remote_config_epochs
                .remove(&id);
        }
        for (id, host) in &live.hosts {
            if previous.hosts.get(id) == Some(host) && links.contains_key(id) {
                continue;
            }
            if let Some(old) = links.remove(id) {
                old.retire();
            }
            let cfg = live.remote(id, host);
            links.insert(
                id.clone(),
                configured_link(&self.store, cfg, host.herdr_target.clone()),
            );
        }
        *self.remotes.lock().unwrap() = links;
        let mut store = self.store.lock().unwrap();
        store.data.launch_defaults = live.defaults.clone();
        if previous.local_target != live.local_target
            || previous.local_target_selected != live.local_target_selected
        {
            store.data.local_herdr_target = Some(
                live.local_target
                    .clone()
                    .unwrap_or_else(|| self.herdr.target()),
            );
        }
        Ok(settings.view_scoped(&store.data))
    }

    fn herdr_for(&self, host: &str) -> Result<Herdr> {
        let endpoint = if host == LOCAL_HOST {
            Herdr::Local(self.herdr.clone())
        } else {
            Herdr::Remote(
                self.remotes
                    .lock()
                    .unwrap()
                    .get(host)
                    .with_context(|| format!("unknown host {host}"))?
                    .clone(),
            )
        };
        let target = self
            .configured_herdr_target(host)
            .context("Herdr target is unverified; no fallback was attempted")?;
        target.ensure_supported()?;
        anyhow::ensure!(
            endpoint.target() == Some(target),
            "Herdr target changed or is unverified; no fallback was attempted"
        );
        Ok(endpoint)
    }

    fn configured_herdr_target(&self, host: &str) -> Option<HerdrTarget> {
        let store = self.store.lock().unwrap();
        if host == LOCAL_HOST {
            store.data.local_herdr_target.clone()
        } else {
            store
                .data
                .hosts
                .iter()
                .find(|h| h.id == host)
                .and_then(|h| h.herdr_target.clone())
        }
    }

    /// One bounded, read-only request for a watch that was just added.
    async fn check_added_watch(&self, project_id: &str, repository: &str) {
        let minimum = github_interval("DROVER_GITHUB_MIN_CHECK_MS", 30_000);
        {
            let mut checked = self.github_checked.lock().unwrap();
            let now = std::time::Instant::now();
            checked.retain(|_, at| now.duration_since(*at) < minimum);
            if checked.contains_key(repository) {
                return;
            }
            checked.insert(repository.to_owned(), now);
        }
        let _observation = self.github_observations.lock().await;
        let watch = {
            let store = self.store.lock().unwrap();
            store
                .data
                .artifact_data
                .watches
                .iter()
                .find(|w| w.project_id == project_id && w.repository == repository)
                .cloned()
        };
        let Some(watch) = watch else { return };
        let check = match crate::github::GitHub::configured() {
            Ok(client) => {
                let client = client.with_session(self.github_session.clone());
                match tokio::time::timeout(Duration::from_secs(10), client.check_watch(&watch))
                    .await
                {
                    Ok(check) => check,
                    Err(_) => crate::github::WatchCheck {
                        code: Some(crate::github::HealthCode::Timeout),
                        credential_configured: Some(
                            client.credential_configured(&watch.repository),
                        ),
                    },
                }
            }
            Err(_) => crate::github::WatchCheck {
                code: Some(crate::github::HealthCode::ConfigError),
                credential_configured: None,
            },
        };
        let _ = self
            .store
            .lock()
            .unwrap()
            .apply_watch_check(&watch.identity(), check);
    }

    /// A manual press inside the minimum interval returns the current state.
    fn github_press_allowed(&self) -> bool {
        let minimum = github_interval("DROVER_GITHUB_MIN_REFRESH_MS", 5_000);
        // Only a failing watch is protected: healthy refreshes stay immediate.
        let failing = self
            .store
            .lock()
            .unwrap()
            .data
            .artifact_data
            .watches
            .iter()
            .any(|w| w.health_code.is_some());
        let mut pressed = self.github_pressed.lock().unwrap();
        let now = std::time::Instant::now();
        if failing && pressed.is_some_and(|at| now.duration_since(at) < minimum) {
            return false;
        }
        *pressed = Some(now);
        true
    }

    async fn refresh_github(&self) -> Result<()> {
        let _observation = self.github_observations.lock().await;
        let data = self.store.lock().unwrap().data.clone();
        if data.artifact_data.watches.is_empty()
            && !data.artifact_data.artifacts.iter().any(|a| {
                matches!(
                    a.identity,
                    crate::artifacts::ArtifactIdentity::PullRequest { .. }
                )
            })
        {
            return Ok(());
        }
        let client = match crate::github::GitHub::configured() {
            Ok(client) => client,
            Err(error) => {
                self.store
                    .lock()
                    .unwrap()
                    .apply_github(crate::github::SyncResult {
                        pulls: Vec::new(),
                        watches: data
                            .artifact_data
                            .watches
                            .iter()
                            .map(|watch| {
                                (
                                    watch.identity(),
                                    crate::github::WatchCheck {
                                        code: Some(crate::github::HealthCode::ConfigError),
                                        credential_configured: None,
                                    },
                                )
                            })
                            .collect(),
                    })?;
                return Err(error);
            }
        };
        let client = client.with_session(self.github_session.clone());
        let sync = match tokio::time::timeout(Duration::from_secs(20), client.collect(&data)).await
        {
            Ok(sync) => sync,
            Err(_) => {
                let message =
                    "GitHub sync deadline exceeded (20 seconds); last-known observations retained";
                self.store
                    .lock()
                    .unwrap()
                    .apply_github(crate::github::SyncResult {
                        pulls: Vec::new(),
                        watches: data
                            .artifact_data
                            .watches
                            .iter()
                            .map(|watch| {
                                (
                                    watch.identity(),
                                    crate::github::WatchCheck {
                                        code: Some(crate::github::HealthCode::Timeout),
                                        credential_configured: None,
                                    },
                                )
                            })
                            .collect(),
                    })?;
                anyhow::bail!(message);
            }
        };
        self.store.lock().unwrap().apply_github(sync)
    }
    async fn continuation_preview(
        &self,
        id: &str,
        action: crate::continuation::Action,
    ) -> Result<crate::continuation::Preview> {
        let run = self.recorded_run(id)?;
        let panes = self.host_panes(&run.host).await;
        let run = self.record_run_observation(&run, &panes)?;
        self.verify_archive_absence(&run)
            .await
            .map_err(|e| anyhow::anyhow!("Continuation refused: {e:#}"))?;
        let store = self.store.lock().unwrap();
        self.validate_recorded_endpoint(&store.data, &run)?;
        crate::continuation::preview(&store.data, &run, action)
    }
    async fn confirm_resume_binding(&self, id: &str) -> Result<bool> {
        let run = self.recorded_run(id)?;
        let Some(attempt) = run
            .continuations
            .last()
            .filter(|a| a.preview.action == crate::continuation::Action::Resume)
        else {
            return Ok(false);
        };
        if run.status == RunStatus::Running {
            return Ok(true);
        }
        anyhow::ensure!(
            matches!(run.status, RunStatus::Launching | RunStatus::Unknown),
            "Resume phase changed"
        );
        let Some(proof) = self.control_proof(&run) else {
            return Ok(false);
        };
        let old = attempt
            .preview
            .native_session
            .as_ref()
            .and_then(|w| w.identity.process.as_ref())
            .context("No original native image")?;
        let process = proof
            .identity()
            .process
            .as_ref()
            .context("No current native image")?;
        anyhow::ensure!(
            proof.identity().cli_version
                == attempt
                    .preview
                    .native_session
                    .as_ref()
                    .unwrap()
                    .identity
                    .cli_version
                && process.image.same_file(&old.image),
            "Resumed native image/version changed"
        );
        let endpoint = self.endpoint_for_run(&run)?;
        let panes = self
            .host_panes(&run.host)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        let frame = crate::continuation::presence_frame(&run, &panes);
        if matching_instance(&run, &frame, &endpoint.session()).is_err() {
            return Ok(false);
        }
        let mut store = self.store.lock().unwrap();
        self.validate_recorded_endpoint(&store.data, &run)?;
        let current = store
            .data
            .runs
            .iter()
            .find(|r| r.id == run.id)
            .context("Unknown resumed run")?;
        anyhow::ensure!(
            current.status == run.status
                && current.continuations.last().map(|a| &a.request_id) == Some(&attempt.request_id),
            "Resume phase changed while binding"
        );
        proof.valid_for(current)?;
        let previous = store.data.clone();
        let at = crate::state::now_ms();
        if let Err(error) = store.update_run(id, |r| {
            r.status = RunStatus::Running;
            r.detail = "Continues the original native conversation; initial task was not repeated. Native readiness remains unknown".into();
            r.awaiting_owner = None;
            r.confirm_resumed(at);
        }) {
            store.data = previous;
            return Err(error);
        }
        Ok(true)
    }
    async fn reconcile_closed_resume(&self, run: &Run) -> Result<bool> {
        let Some(attempt) = run
            .continuations
            .last()
            .filter(|a| a.preview.action == crate::continuation::Action::Resume)
        else {
            return Ok(false);
        };
        if run.status != RunStatus::Unknown
            || run.pane_id.is_none()
            || crate::continuation::process_may_be_alive(run)
        {
            return Ok(false);
        }
        let endpoint = self.endpoint_for_run(run)?;
        let panes = self
            .host_panes(&run.host)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        if panes
            .iter()
            .any(|p| Some(&p.pane_id) == run.pane_id.as_ref())
        {
            return Ok(false);
        }
        let mut original = run.clone();
        original.status = RunStatus::Running;
        original.pane_id = attempt.previous_pane.clone();
        original.terminal_id = attempt.previous_terminal.clone();
        original.exited_ms = attempt.preview.exited_ms;
        original.native_session = attempt.preview.native_session.clone();
        self.verify_archive_absence(&original)
            .await
            .map_err(|e| anyhow::anyhow!("Continuation refused: {e:#}"))?;
        crate::continuation::native_not_running(
            attempt
                .preview
                .native_session
                .as_ref()
                .context("No original native witness")?,
        )?;
        anyhow::ensure!(
            endpoint.target() == run.herdr_target,
            "Resume endpoint changed"
        );
        let mut store = self.store.lock().unwrap();
        self.validate_recorded_endpoint(&store.data, run)?;
        let current = store
            .data
            .runs
            .iter()
            .find(|r| r.id == run.id)
            .context("Unknown resumed run")?;
        anyhow::ensure!(
            current == run,
            "Resume changed during absence reconciliation"
        );
        store.update_run(&run.id,|r|{r.status=RunStatus::Running;r.pane_id=original.pane_id.clone();r.terminal_id=original.terminal_id.clone();r.exited_ms=original.exited_ms;r.native_session=original.native_session.clone();r.completed_ms=attempt.previous_completed_ms;r.completion_outcome=None;r.completion_identity=None;r.reported_status=attempt.previous_reported_status.clone();r.reported_ms=attempt.previous_reported_ms;r.awaiting_owner=None;r.continuations.last_mut().unwrap().observed_closed_ms=Some(crate::state::now_ms());r.detail="Resume delivery remains unconfirmed; its provisional pane is gone and the original stopped record is retained. Nothing was repeated".into();})?;
        Ok(true)
    }
    async fn continuation_status(&self, request: &str) -> Result<Option<Run>> {
        let _guard = self.interactions.lock().await;
        let saved = {
            let store = self.store.lock().unwrap();
            store
                .data
                .continuation_receipts
                .get(request)
                .and_then(|a| store.data.runs.iter().find(|r| r.id == a.result_run_id))
                .cloned()
        };
        let Some(mut run) = saved else {
            return Ok(None);
        };
        if run.status == RunStatus::Unknown
            && run
                .continuations
                .last()
                .is_some_and(|a| a.preview.action == crate::continuation::Action::Resume)
        {
            if !self.confirm_resume_binding(&run.id).await? {
                self.reconcile_closed_resume(&run).await?;
            }
            return Ok(Some(self.recorded_run(&run.id)?));
        }
        if run.status == RunStatus::Unknown && run.agent_session.is_some() {
            let endpoint = self.endpoint_for_run(&run)?;
            let panes = self
                .host_panes(&run.host)
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            if run.pane_id.is_none() {
                if let Some(tab) = endpoint
                    .find_tab_pane(&recorded_continuation_label(&run))
                    .await
                    .map_err(|e| anyhow::anyhow!(e.message))?
                {
                    run.pane_id = Some(tab.pane_id);
                    run.terminal_id = tab.terminal_id;
                }
            }
            if matching_instance(&run, &panes, &endpoint.session()).is_ok() {
                let mut store = self.store.lock().unwrap();
                self.validate_recorded_endpoint(&store.data, &run)?;
                let current = store
                    .data
                    .runs
                    .iter()
                    .find(|r| r.id == run.id)
                    .context("Unknown continuation")?;
                anyhow::ensure!(
                    current.status == RunStatus::Unknown
                        && current.agent_session == run.agent_session
                        && current.herdr_target == run.herdr_target,
                    "Continuation changed while reconciling"
                );
                store.update_run(&run.id, |r| {
                    r.pane_id = run.pane_id.clone();
                    r.terminal_id = run.terminal_id.clone();
                    r.status = RunStatus::Running;
                    r.detail =
                        "Native continuation observed; no launch or task was repeated".into();
                })?;
                run = store
                    .data
                    .runs
                    .iter()
                    .find(|r| r.id == run.id)
                    .unwrap()
                    .clone();
            }
        }
        Ok(Some(run))
    }
    async fn continue_run(
        self: &Arc<Self>,
        request: &str,
        expected: &crate::continuation::Preview,
    ) -> Result<Run> {
        let _guard = self.interactions.lock().await;
        {
            let store = self.store.lock().unwrap();
            if let Some(run) = store.accepted_continuation(request, expected)? {
                return Ok(run);
            }
        }
        let fresh = self
            .continuation_preview(&expected.run_id, expected.action)
            .await?;
        anyhow::ensure!(fresh == *expected, "Continuation changed; preview again");
        self.verify_workflow_host(&expected.settings).await?;
        // Directory/host preflight cannot turn an old exit observation into current absence.
        self.verify_archive_absence(&self.recorded_run(&expected.run_id)?)
            .await
            .map_err(|e| anyhow::anyhow!("Continuation refused: {e:#}"))?;
        self.take_authentication_admission(&format!("continuation:{request}"), &expected.settings)?;
        let (run, created) = {
            let mut store = self.store.lock().unwrap();
            let previous = store
                .data
                .runs
                .iter()
                .find(|r| r.id == expected.run_id)
                .context("Unknown predecessor")?;
            self.validate_recorded_endpoint(&store.data, previous)?;
            store.begin_continuation(request, expected)?
        };
        if created {
            if expected.action == crate::continuation::Action::LaunchAgain {
                self.spawn_recorded(run.clone());
            } else {
                let hub = self.clone();
                let started = run.clone();
                tokio::spawn(async move {
                    let id = started.id.clone();
                    let worker = hub.clone();
                    if tokio::spawn(async move { worker.start_launch(started).await })
                        .await
                        .is_err()
                    {
                        hub.set(&id, |r| {
                            r.status = RunStatus::Unknown;
                            r.detail =
                                "Resume outcome unknown; never repeated automatically".into();
                        });
                    }
                    // A definite pre-start refusal retains the old stopped identity and history.
                    hub.set(&id, |r| {
                        if r.status == RunStatus::Failed {
                            if let Some(a) = r.continuations.last() {
                                r.pane_id = a.previous_pane.clone();
                                r.terminal_id = a.previous_terminal.clone();
                                r.exited_ms = a.preview.exited_ms;
                                r.completed_ms = a.previous_completed_ms;
                                r.completion_outcome = a.previous_completion_outcome;
                                r.completion_identity = a.previous_completion_identity.clone();
                                r.reported_status = a.previous_reported_status.clone();
                                r.reported_ms = a.previous_reported_ms;
                                r.status = RunStatus::Running;
                            }
                        }
                    });
                });
            }
        }
        Ok(run)
    }

    /// Validate, record the run as `launching`, and finish the launch in the
    /// background so the owner sees progress.
    async fn launch_configured(
        self: &Arc<Self>,
        workstream_id: &str,
        selection: LaunchSelection<'_>,
        settings: Option<crate::workflow::EffectiveLaunch>,
        confirmation: Option<(&str, &crate::workflow::LaunchOptions)>,
    ) -> Result<Run> {
        let LaunchSelection {
            cwd,
            cli,
            host,
            agent_kind,
        } = selection;
        if !self.store.lock().unwrap().has_workstream(workstream_id) {
            anyhow::bail!("unknown workstream {workstream_id}");
        }
        crate::workflow::supported_cli(cli)?;
        self.ensure_host_connected(
            host,
            &format!("host {host} is not connected, so nothing was launched"),
        )?;
        let herdr = self.herdr_for(host)?;
        if host != LOCAL_HOST && cli != "claude" {
            anyhow::bail!("remote launches currently support Claude Code only");
        }
        if !Path::new(cwd).is_absolute() {
            anyhow::bail!("working directory must be an absolute path");
        }
        match &herdr {
            Herdr::Local(_) => {
                if !crate::filesystem_probe({
                    let cwd = cwd.to_owned();
                    move || Ok(Path::new(&cwd).is_dir())
                })
                .await?
                {
                    anyhow::bail!("working directory does not exist on this host: {cwd}");
                }
            }
            Herdr::Remote(l) => {
                let st = l.status();
                if st.state != HostState::Connected {
                    anyhow::bail!(
                        "host {host} is not connected, so nothing was launched: {}",
                        st.detail
                    );
                }
            }
        }
        let launch_settings = settings
            .as_ref()
            .context("Launch settings are required for authentication admission")?;
        let scope = confirmation
            .map(|(id, _)| format!("workflow:{id}"))
            .unwrap_or_else(|| format!("direct:{workstream_id}"));
        self.take_authentication_admission(&scope, launch_settings)?;
        let server_session = herdr.session();
        let (run, created) = if let (Some((request_id, options)), Some(settings)) =
            (confirmation, settings.as_ref())
        {
            self.store.lock().unwrap().create_preflighted_workflow_run(
                request_id,
                settings.clone(),
                &server_session,
                options,
            )?
        } else if let Some(settings) = settings {
            (
                self.store.lock().unwrap().create_run_with_launch(
                    workstream_id,
                    cli,
                    cwd,
                    &server_session,
                    Some(settings),
                )?,
                true,
            )
        } else {
            (
                self.store.lock().unwrap().create_named_run_on(
                    host,
                    workstream_id,
                    cli,
                    cwd,
                    &server_session,
                    agent_kind,
                )?,
                true,
            )
        };
        if !created {
            return Ok(run);
        }
        self.spawn_recorded(run.clone());
        Ok(run)
    }

    fn spawn_recorded(self: &Arc<Self>, run: Run) {
        let hub = self.clone();
        tokio::spawn(async move {
            let id = run.id.clone();
            let h = hub.clone();
            if tokio::spawn(async move { h.finish_launch(run).await })
                .await
                .is_err()
            {
                hub.set(&id, |r| {
                    r.status = RunStatus::Unknown;
                    r.detail = "Launch outcome unknown: the launch task crashed".into();
                });
            }
            hub.release_failed_source(&id).await;
        });
    }

    /// Adopt the live pane `pane_id`. Only a pane that Herdr reports as a
    /// Claude Code agent with a terminal ID can be tied to a run later.
    async fn adopt(
        &self,
        workstream_id: &str,
        pane_id: &str,
        agent_kind: crate::state::AgentKind,
    ) -> Result<Run> {
        if !self.store.lock().unwrap().has_workstream(workstream_id) {
            anyhow::bail!("unknown workstream {workstream_id}");
        }
        let panes = self
            .herdr_for(LOCAL_HOST)?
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
        if let Some(r) = store
            .data
            .runs
            .iter()
            .find(|r| tracks_local_pane(r, pane, &self.herdr.session))
        {
            anyhow::bail!("pane {pane_id} is already tracked as {}", r.id);
        }
        store.adopt_named_run(
            workstream_id,
            "claude",
            &self.herdr.session,
            pane,
            agent_kind,
        )
    }

    async fn host_panes(&self, host: &str) -> Result<Vec<Pane>, HerdrError> {
        let herdr = self.herdr_for(host).map_err(|e| HerdrError {
            kind: "host_unreachable".into(),
            message: e.to_string(),
        })?;
        if let Herdr::Remote(link) = &herdr {
            if !link.is_connected() {
                return Err(HerdrError {
                    kind: "host_unreachable".into(),
                    message: "showing the last known state; host is not connected".into(),
                });
            }
        }
        herdr.panes().await
    }

    /// Where a launch goes. A run with a workstream gets that workstream's owned
    /// workspace on this host and Herdr target, created once, found again by
    /// its label marker and never adopted or substituted. Everything else either
    /// keeps today's placement with a stated reason or is refused with one.
    async fn workspace_placement(&self, run: &Run, herdr: &Herdr) -> Placement {
        let Some(target) = run.herdr_target.clone() else {
            return Placement::Refused("run target is uncertain; no fallback was attempted".into());
        };
        if target.backend != crate::herdr::HerdrBackend::Tui {
            return Placement::Refused(
                "Workspace grouping is disabled for a Herdr Core target".into(),
            );
        }
        let names = {
            let store = self.store.lock().unwrap();
            store
                .data
                .workstreams
                .iter()
                .find(|w| w.id == run.workstream_id)
                .and_then(|w| {
                    let project = store.data.projects.iter().find(|p| p.id == w.project_id)?;
                    Some((project.id.clone(), project.name.clone(), w.name.clone()))
                })
        };
        let Some((project_id, project_name, workstream_name)) = names else {
            return Placement::Ungrouped("the run has no workstream".into());
        };
        let key = crate::state::WorkspaceKey {
            project_id,
            workstream_id: run.workstream_id.clone(),
            host: run.host.clone(),
            target,
        };
        let _lock = self.workspace_lock.lock().await;
        // The same identity binds every remote call to the run's spoke, Herdr
        // session and target; a local Herdr ignores it.
        let probe_id = format!("{}:workspace", run.id);
        let identity = |id| workspace_identity(run, id);
        let unavailable = |e: HerdrError| {
            if e.kind == "spoke_unsupported" {
                // An older spoke: today's placement, with the named reason.
                Placement::Ungrouped(format!(
                    "the spoke on host {} predates Herdr workspace operations (spoke PROTOCOL 6): {}",
                    run.host, e.message
                ))
            } else if e.kind == crate::herdr::WORKSPACE_UNSUPPORTED {
                Placement::Refused(format!(
                    "Workspace grouping is unavailable (Herdr 0.9.5 or newer is required): {}",
                    e.message
                ))
            } else {
                Placement::Refused(format!("Herdr unavailable: {}", e.message))
            }
        };
        if let Err(e) = herdr.probe_workspace_support(&identity(&probe_id)).await {
            return unavailable(e);
        }
        let workspaces = match herdr.workspaces(&identity(&probe_id)).await {
            Ok(list) => list,
            Err(e) => return unavailable(e),
        };
        let (binding, intent) = {
            let store = self.store.lock().unwrap();
            (store.workspace_binding(&key), store.workspace_intent(&key))
        };
        if let Some(binding) = &binding {
            match workspaces
                .iter()
                .find(|w| w.workspace_id == binding.workspace_id)
            {
                Some(found) if crate::herdr::label_has_marker(&found.label, &binding.token) => {
                    return Placement::Workspace(found.workspace_id.clone())
                }
                Some(found) => {
                    return Placement::Refused(format!(
                        "Herdr workspace {} no longer carries Drover's marker {}, so it is not \
                         Drover's workspace. Drover will not adopt it or launch into another \
                         workspace. Restore the marker at the end of its label, or close that workspace, to continue",
                        found.workspace_id,
                        crate::herdr::workspace_marker(&binding.token)
                    ))
                }
                // Absent: the owner closed it. Recreate below and rebind.
                None => {}
            }
        }
        if let Some(intent) = &intent {
            if let Some(found) = workspaces
                .iter()
                .find(|w| crate::herdr::label_has_marker(&w.label, &intent.token))
            {
                return self.settle_workspace(&key, &found.workspace_id, &intent.token);
            }
            let age = crate::state::now_ms().saturating_sub(intent.started_ms);
            // Whatever the journal says about its outcome, an entry that is still
            // here was never settled: it may have created a workspace, so it is
            // unknown. Its token is not replaced until the window has passed.
            if age < WORKSPACE_CREATE_SETTLE.as_millis() as u64 {
                return Placement::Refused(format!(
                    "A Herdr workspace create ({}) has an unknown outcome and is not retried \
                     yet; launch again shortly",
                    intent.request_id
                ));
            }
        }
        let token = crate::random_hex(16);
        let request_id = format!("workspace_{}", crate::random_hex(8));
        let label = crate::herdr::workspace_label(&project_name, &workstream_name, &token);
        let journalled =
            self.store
                .lock()
                .unwrap()
                .journal_workspace_create(crate::state::WorkspaceIntent {
                    key: key.clone(),
                    request_id: request_id.clone(),
                    token: token.clone(),
                    started_ms: crate::state::now_ms(),
                    outcome_unknown: false,
                });
        if let Err(e) = journalled {
            return Placement::Refused(format!(
                "could not journal the workspace create; nothing was sent to Herdr: {e:#}"
            ));
        }
        match herdr
            .create_workspace(&identity(&request_id), &run.cwd, &label)
            .await
        {
            Ok(created) if crate::herdr::label_has_marker(&created.label, &token) => {
                self.settle_workspace(&key, &created.workspace_id, &token)
            }
            Ok(_) => {
                self.match_unknown_workspace(run, herdr, &key, &token, &request_id)
                    .await
            }
            // Only Herdr's own parameter refusal, a Herdr that could not even
            // start, or the spoke's own `bad_request` (it checks the directory
            // and label before it journals or calls Herdr) proves nothing was
            // created.
            //
            // `bad_request` is trusted as "nothing was created" only because the
            // spoke raises it before it journals the request or calls Herdr
            // (`SpokeRequest::CreateWorkspace` in spoke.rs). It must stay a
            // pre-Herdr validation kind: a `bad_request` raised after Herdr was
            // called would clear the intent for a workspace that may exist.
            Err(e)
                if matches!(
                    e.kind.as_str(),
                    crate::herdr::WORKSPACE_REFUSED | "not_installed" | "bad_request"
                ) =>
            {
                match self.store.lock().unwrap().clear_workspace_intent(&key) {
                    Ok(()) => Placement::Refused(format!(
                        "Herdr could not create the workspace: {}",
                        e.message
                    )),
                    Err(save) => Placement::Refused(format!(
                        "Herdr could not create the workspace ({}), and Drover could not record \
                         that in its workspace journal: {save:#}",
                        e.message
                    )),
                }
            }
            // Every other error says nothing about whether it was created.
            Err(_) => {
                self.match_unknown_workspace(run, herdr, &key, &token, &request_id)
                    .await
            }
        }
    }

    fn settle_workspace(
        &self,
        key: &crate::state::WorkspaceKey,
        workspace_id: &str,
        token: &str,
    ) -> Placement {
        match self
            .store
            .lock()
            .unwrap()
            .bind_workspace(key, workspace_id, token)
        {
            Ok(()) => Placement::Workspace(workspace_id.into()),
            Err(e) => Placement::Refused(format!(
                "could not record the workspace binding; nothing was launched: {e:#}"
            )),
        }
    }

    /// After a create whose outcome is unknown: list and match the journalled
    /// marker. Never create again here.
    async fn match_unknown_workspace(
        &self,
        run: &Run,
        herdr: &Herdr,
        key: &crate::state::WorkspaceKey,
        token: &str,
        request_id: &str,
    ) -> Placement {
        if let Err(e) = self
            .store
            .lock()
            .unwrap()
            .mark_workspace_outcome_unknown(key)
        {
            return Placement::Refused(format!(
                "The Herdr workspace create ({request_id}) has an unknown outcome, and Drover \
                 could not record that in its workspace journal: {e:#}"
            ));
        }
        if let Ok(list) = herdr.workspaces(&workspace_identity(run, request_id)).await {
            if let Some(found) = list
                .iter()
                .find(|w| crate::herdr::label_has_marker(&w.label, token))
            {
                return self.settle_workspace(key, &found.workspace_id, token);
            }
        }
        Placement::Refused(format!(
            "The Herdr workspace create ({request_id}) has an unknown outcome and its marker was \
             not found; it was not retried. Launch again shortly"
        ))
    }

    fn endpoint_for_run(&self, run: &Run) -> Result<Herdr> {
        let endpoint = self.herdr_for(&run.host)?;
        let target = run
            .herdr_target
            .as_ref()
            .context("run target is uncertain; no fallback was attempted")?;
        target.ensure_supported()?;
        anyhow::ensure!(
            endpoint.target().as_ref() == Some(target),
            "run target differs from execution host; no control was sent"
        );
        if let Herdr::Remote(link) = &endpoint {
            if run.spoke_id.is_none() || run.spoke_id != link.pinned() {
                anyhow::bail!("the run belongs to a different or unverified spoke");
            }
        }
        Ok(endpoint)
    }

    async fn view(&self, mut run: Run, panes: &Result<Vec<Pane>, HerdrError>) -> RunView {
        // Summary/detail/background reads reconcile the same native evidence
        // as controls; opening a control sheet is never required to see exit.
        match self.record_view_observation(&run, panes) {
            Ok(updated) => run = updated,
            Err(error) => {
                eprintln!(
                    "could not save observed native state for {}: {error:#}",
                    run.id
                );
                use crate::run_controls::Identity;
                if let Ok(current) = self.recorded_run(&run.id) {
                    if Identity::of(&current, String::new()) == Identity::of(&run, String::new()) {
                        run.attention_since_ms = current.attention_since_ms;
                    }
                }
            }
        }
        let presence = panes
            .as_ref()
            .ok()
            .map(|p| crate::continuation::presence_frame(&run, p));
        let endpoint = self.endpoint_for_run(&run);
        let verification = match &endpoint {
            Err(error) => Verification {
                state: crate::verify::VerificationState::Unverified,
                reason: format!("Execution target uncertain: {error:#}"),
                terminal_absent: false,
                controls: Vec::new(),
                focusable: false,
            },
            Ok(endpoint) => match panes {
                Ok(_) => verify(&run, presence.as_ref().unwrap(), &endpoint.session()),
                Err(e) => unchecked(&format!("Herdr unavailable: {}", e.message)),
            },
        };
        let native_blocked = verification.state == crate::verify::VerificationState::Verified
            && panes.as_ref().ok().is_some_and(|p| {
                p.iter().any(|p| {
                    Some(&p.pane_id) == run.pane_id.as_ref()
                        && p.agent_status.as_deref() == Some("blocked")
                })
            });
        let trust_request_id = if run.host == LOCAL_HOST
            && run.cli == "claude"
            && run.awaiting_owner.as_deref() == Some("trust_folder")
            && run.trust_decision.is_none()
            && verification.controls.iter().any(|c| c == "focus")
        {
            match self.herdr.read_agent(run.pane_id.as_deref().unwrap()).await {
                Ok(screen) => local_trust_keys(&screen, &run.cwd, true)
                    .await
                    .map(|_| trust_id(&run, &screen)),
                Err(_) => None,
            }
        } else {
            None
        };
        let exit_claim_attention = claim_attention(&self.store.lock().unwrap().data, &run);
        let stale = self.stale_notice(&run, panes).map(Box::new);
        let unverified_archive = self
            .store
            .lock()
            .unwrap()
            .data
            .unverified_archives
            .get(&run.id)
            .cloned()
            .map(Box::new);
        let owner_prompt_unknown: Vec<String> = self
            .store
            .lock()
            .unwrap()
            .data
            .deliveries
            .iter()
            .filter(|d| d.run_id == run.id && d.unresolved_unknown())
            .map(|d| d.request_id.clone())
            .collect();
        RunView {
            observation_ms: (panes.is_ok()
                && endpoint.is_ok()
                && matches!(
                    verification.state,
                    crate::verify::VerificationState::Verified
                        | crate::verify::VerificationState::Gone
                )
                && run.pane_id.is_some()
                && run.terminal_id.is_some()
                && run.agent_session.is_some())
            .then(crate::state::now_ms),
            exit_claim_attention,
            run,
            verification,
            trust_request_id,
            native_blocked,
            stale,
            unverified_archive,
            owner_prompt_unknown,
            owner_prompts: Vec::new(),
            send_control: None,
        }
    }

    /// Reconcile only current, exact-target native evidence while the final
    /// Store lock is held. Observation and durability share one transaction.
    fn record_run_observation(
        &self,
        expected: &Run,
        panes: &Result<Vec<Pane>, HerdrError>,
    ) -> Result<Run> {
        self.record_observation(expected, panes, true)
    }
    /// Read-only views reconcile approval and attention but never record an
    /// exit: a GET must not persist state that authorizes archive or disables controls.
    fn record_view_observation(
        &self,
        expected: &Run,
        panes: &Result<Vec<Pane>, HerdrError>,
    ) -> Result<Run> {
        self.record_observation(expected, panes, false)
    }
    fn record_observation(
        &self,
        expected: &Run,
        panes: &Result<Vec<Pane>, HerdrError>,
        may_record_exit: bool,
    ) -> Result<Run> {
        use crate::run_controls::Identity;
        let endpoint = self.endpoint_for_run(expected).ok();
        let mut store = self.store.lock().unwrap();
        let index = store
            .data
            .runs
            .iter()
            .position(|r| r.id == expected.id)
            .context("unknown run")?;
        let current = store.data.runs[index].clone();
        anyhow::ensure!(
            Identity::of(&current, String::new()) == Identity::of(expected, String::new()),
            "Run identity changed during native observation"
        );
        let observation = endpoint
            .filter(|_| {
                self.validate_recorded_endpoint(&store.data, &current)
                    .is_ok()
            })
            .and_then(|endpoint| {
                panes
                    .as_ref()
                    .ok()
                    .map(|live| crate::continuation::observe(&current, live, &endpoint.session()))
            })
            .unwrap_or_default();
        let mut observation = observation;
        if observation.absent() && current.exited_ms.is_none() {
            let confirmed = may_record_exit
                && self
                    .absences
                    .observe(&current.id, true, panes.is_ok(), crate::state::now_ms());
            if !confirmed {
                observation.withhold_absence();
            }
        } else if may_record_exit {
            self.absences
                .observe(&current.id, false, panes.is_ok(), crate::state::now_ms());
        }
        let active = current.completion_needs_attention()
            || !current.unacknowledged_input_ids().is_empty()
            || (current.status == RunStatus::Launching
                && current.awaiting_owner.is_some()
                && observation.verified)
            || observation.native_blocked();
        let mut updated = current.clone();
        observation.reconcile(&mut updated);
        if active && updated.attention_since_ms.is_none() {
            updated.attention_since_ms = Some(crate::state::now_ms());
        } else if !active && panes.is_ok() {
            updated.attention_since_ms = None;
        }
        if updated == current {
            return Ok(current);
        }
        let attention_since_ms = updated.attention_since_ms;
        let previous = store.data.clone();
        match store.update_run(&current.id, |r| *r = updated) {
            Ok(run) => Ok(run),
            Err(error) => {
                store.data = previous;
                // Keep the observed queue age in memory. Exit and control
                // evidence can authorize later actions and stays rolled back.
                store.data.runs[index].attention_since_ms = attention_since_ms;
                Err(error)
            }
        }
    }
    fn record_attention_observation(&self, host: &str, panes: &Result<Vec<Pane>, HerdrError>) {
        let runs: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .filter(|run| run.host == host)
            .cloned()
            .collect();
        for run in runs {
            if let Err(error) = self.record_run_observation(&run, panes) {
                eprintln!("could not save observed native state: {error:#}");
            }
        }
    }
    fn recorded_run(&self, id: &str) -> Result<Run> {
        self.store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .find(|r| r.id == id)
            .cloned()
            .with_context(|| format!("unknown run {id}"))
    }

    async fn decide_trust(&self, run_id: &str, request_id: &str, allow: bool) -> Result<RunView> {
        let _guard = self.interactions.lock().await;
        let run = self.recorded_run(run_id)?;
        if run.archived_ms.is_some() {
            anyhow::bail!("Restore this archived run before executing input");
        }
        if run.host != LOCAL_HOST {
            anyhow::bail!("remote native input is unavailable; open the pane");
        }
        self.endpoint_for_run(&run)?;
        if let Some(previous) = &run.trust_decision {
            if previous.request_id != request_id || previous.allow != allow {
                anyhow::bail!("this run already has a different trust decision");
            }
            return Ok(self.view(run, &self.herdr.panes().await).await);
        }
        if run.cli != "claude" || run.awaiting_owner.as_deref() != Some("trust_folder") {
            anyhow::bail!("the trust request expired or is unavailable; open the pane");
        }
        let panes = self
            .herdr
            .panes()
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        if verify(&run, &panes, &self.herdr.session)
            .controls
            .is_empty()
        {
            anyhow::bail!("the run's pane is not verified");
        }
        let pane = run.pane_id.as_deref().unwrap();
        let screen = self
            .herdr
            .read_agent(pane)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        if trust_id(&run, &screen) != request_id {
            anyhow::bail!("the native request changed; refresh before deciding");
        }
        let keys = local_trust_keys(&screen, &run.cwd, allow)
            .await
            .context("the native dialog is no longer addressable; open the pane")?;
        // Save intent before any key is sent, so cancellation/restart cannot repeat input.
        self.store
            .lock()
            .unwrap()
            .begin_trust_decision(run_id, request_id, allow)?;
        let _delivery = TrustDelivery {
            store: &self.store,
            run_id,
        };
        let sent = self.herdr.send_keys(pane, &keys).await.is_ok();
        let updated = self.store.lock().unwrap().update_run(run_id, |r| {
            r.trust_decision.as_mut().unwrap().outcome.submitted(sent)
        })?;
        Ok(self.view(updated, &Ok(panes)).await)
    }

    /// Some CLIs create a conversation only on their first turn. Pin it when
    /// that launched process first reports through its run-scoped MCP bridge.
    /// Once recorded, a later conversation can never replace it.
    async fn capture_reporting_session(&self, run_id: &str) {
        let Ok(run) = self.recorded_run(run_id) else {
            return;
        };
        if self.endpoint_for_run(&run).is_err()
            || run.host != LOCAL_HOST
            || run.adopted
            || run.agent_session.is_some()
            || !matches!(run.status, RunStatus::Launching | RunStatus::Running)
        {
            return;
        }
        let Ok(panes) = self.herdr.panes().await else {
            return;
        };
        if matching_instance(&run, &panes, &self.herdr.session).is_err() {
            return;
        }
        let session = panes
            .iter()
            .find(|p| Some(&p.pane_id) == run.pane_id.as_ref())
            .and_then(|p| p.agent_session.clone());
        if let Some(session) = session {
            self.set(run_id, |r| {
                if matches!(r.status, RunStatus::Launching | RunStatus::Running) {
                    r.pin_session(Some(session));
                }
            });
        }
    }

    /// The send control for one run, from the same evidence the dispatcher uses.
    fn prompt_gate(
        &self,
        run: &Run,
        panes: &Result<Vec<Pane>, HerdrError>,
    ) -> crate::run_controls::Capability {
        let (outage, unresolved) = {
            let store = self.store.lock().unwrap();
            (
                run.host == LOCAL_HOST && store.data.host_outages.contains_key(&self.herdr.session),
                store.data.unresolved_prompt(&run.id),
            )
        };
        let session = self.run_session(run);
        crate::run_controls::prompt_capability(
            run,
            &crate::run_controls::PromptInputs {
                unresolved_prompt: unresolved,
                host_outage: outage,
                host_offline: self.host_offline(run),
                endpoint: self
                    .endpoint_for_run(run)
                    .map(|_| ())
                    .map_err(|e| format!("{e:#}")),
                panes: panes
                    .as_ref()
                    .map(Vec::as_slice)
                    .map_err(|e| e.message.clone()),
                session: &session,
            },
        )
    }

    /// The Herdr session of the endpoint that runs this run.
    fn run_session(&self, run: &Run) -> String {
        self.herdr_for(&run.host)
            .map(|endpoint| endpoint.session())
            // Never the local session: no run can match this, so a remote run
            // without a verified endpoint cannot pass any session comparison.
            .unwrap_or_else(|_| UNRESOLVED_SESSION.to_string())
    }

    /// A remote run whose host has no connected spoke. Owner prompts for it
    /// stay queued, and nothing is sent, until the link returns.
    fn host_offline(&self, run: &Run) -> bool {
        run.host != LOCAL_HOST
            && self
                .remotes
                .lock()
                .unwrap()
                .get(&run.host)
                .is_none_or(|link| !link.is_connected())
    }

    async fn owner_prompts(&self, run_id: &str) -> Result<Response> {
        let run = self.recorded_run(run_id)?;
        let panes = self.host_panes(&run.host).await;
        let owner_prompts = self.store.lock().unwrap().deliveries_for(run_id);
        let send = self.prompt_gate(&run, &panes);
        Ok(Response::OwnerPrompts {
            ok: true,
            owner_prompts,
            send,
        })
    }

    /// Freeze the prompt and queue it, then try the head at once. A refusal
    /// leaves nothing behind, so the caller keeps its draft.
    async fn queue_owner_prompt(
        &self,
        run_id: &str,
        request_id: &str,
        content: &str,
    ) -> Result<Response> {
        let existing = self.store.lock().unwrap().delivery(request_id);
        if existing.is_none() {
            let run = self.recorded_run(run_id)?;
            let panes = self.host_panes(&run.host).await;
            let gate = self.prompt_gate(&run, &panes);
            anyhow::ensure!(gate.enabled, "{}", gate.reason);
        }
        self.store
            .lock()
            .unwrap()
            .enqueue_owner_prompt(run_id, request_id, content)?;
        if existing.is_none() {
            self.deliver_owner_prompt(run_id).await;
        }
        self.owner_prompts(run_id).await
    }

    /// Attempt each run's head once. Called on a timer and after every enqueue.
    async fn deliver_owner_prompts(&self) {
        let runs: Vec<String> = {
            let store = self.store.lock().unwrap();
            let mut ids: Vec<String> = Vec::new();
            for d in &store.data.deliveries {
                if matches!(d.state, DeliveryState::Queued | DeliveryState::Submitted)
                    && !ids.contains(&d.run_id)
                {
                    ids.push(d.run_id.clone());
                }
            }
            ids
        };
        for run_id in runs {
            self.deliver_owner_prompt(&run_id).await;
        }
    }

    /// Send the head prompt only to a verified idle instance of the recorded
    /// conversation, and never more than once.
    async fn deliver_owner_prompt(&self, run_id: &str) {
        let Ok(run) = self.recorded_run(run_id) else {
            return;
        };
        if run.archived_ms.is_some() || run.exited_ms.is_some() {
            self.store
                .lock()
                .unwrap()
                .settle_submitted_unknown(run_id, crate::state::now_ms());
            let reason = if run.archived_ms.is_some() {
                "The run was archived; nothing was sent"
            } else {
                "The agent exited; nothing was sent"
            };
            let _ = self
                .store
                .lock()
                .unwrap()
                .fail_queued_deliveries(run_id, reason);
            return;
        }
        // Whatever the pane shows, a submission is not left open indefinitely.
        self.store
            .lock()
            .unwrap()
            .cap_submitted(run_id, crate::state::now_ms());
        // Evidence is only as new as the snapshot, not the moment it is read.
        let snapshot_ms = crate::state::now_ms();
        let Ok(panes) = self.host_panes(&run.host).await else {
            self.hold_owner_prompt(run_id, &self.unobserved_reason(&run));
            return;
        };
        // The 60 s clock runs only on ticks that actually observed the pane.
        // A lost identity can never be proven again, so it settles at once.
        match self.observe_prompt_delivery(&run, &panes, snapshot_ms) {
            PaneObservation::Observed => {
                self.store
                    .lock()
                    .unwrap()
                    .expire_submitted(run_id, crate::state::now_ms());
            }
            PaneObservation::IdentityLost => {
                self.store
                    .lock()
                    .unwrap()
                    .settle_submitted_identity_lost(run_id, crate::state::now_ms());
            }
            PaneObservation::Unobserved => {}
        }
        let head = {
            let mut store = self.store.lock().unwrap();
            let now = crate::state::now_ms();
            let head = store.next_deliverable(run_id, now);
            if head.is_none() {
                // Say why the queued prompt waits; when it is delivered is unchanged.
                store.note_saved_answer_wait(run_id, now);
            }
            head
        };
        let Some(head) = head else {
            return;
        };
        if let Some(reason) = self.prompt_wait_reason(&run, &panes) {
            self.hold_owner_prompt(run_id, &reason);
            return;
        }
        // Re-observe under the same input gate as trust, wakes and controls so
        // no other send can stale the evidence between check and input.
        let _guard = self.interactions.lock().await;
        let Ok(run) = self.recorded_run(run_id) else {
            return;
        };
        let Ok(panes) = self.host_panes(&run.host).await else {
            self.hold_owner_prompt(run_id, &self.unobserved_reason(&run));
            return;
        };
        if let Some(reason) = self.prompt_wait_reason(&run, &panes) {
            self.hold_owner_prompt(run_id, &reason);
            return;
        }
        let Some(pane) = self.prompt_pane(&run, &panes) else {
            return;
        };
        let Ok(endpoint) = self.endpoint_for_run(&run) else {
            return;
        };
        let claimed = {
            let mut store = self.store.lock().unwrap();
            if self.validate_recorded_endpoint(&store.data, &run).is_err()
                || store
                    .next_deliverable(run_id, crate::state::now_ms())
                    .is_none_or(|d| d.request_id != head.request_id)
            {
                return;
            }
            store.claim_delivery(run_id, &head.request_id)
        };
        let Ok(claimed) = claimed else {
            return;
        };
        // A dropped request must not leave `submitting` behind: the text may
        // already be in the pane.
        let mut guard = PromptDelivery {
            store: &self.store,
            run_id,
            request_id: &claimed.request_id,
            armed: true,
        };
        let (state, detail) = match &endpoint {
            Herdr::Local(_) => match self.herdr.prompt(&pane.pane_id, &claimed.content).await {
                Ok(()) => (
                    DeliveryState::Submitted,
                    "Sent to the terminal; receipt is not confirmed".to_string(),
                ),
                // Fixed text per kind: Herdr's own message could echo the argv.
                Err(e) => match nothing_sent(&e.kind) {
                    Some(detail) => (DeliveryState::Failed, detail),
                    None => (DeliveryState::Unknown, PROMPT_UNKNOWN.to_string()),
                },
            },
            Herdr::Remote(link) => {
                self.remote_prompt_outcome(&run, link, &claimed.request_id, &claimed.content)
                    .await
            }
        };
        guard.armed = false;
        self.store.lock().unwrap().settle_delivery_forced(
            run_id,
            &claimed.request_id,
            state,
            &detail,
        );
    }

    /// Why the head cannot be sent right now; `None` when the run is verified idle.
    fn prompt_wait_reason(&self, run: &Run, panes: &[Pane]) -> Option<String> {
        let host_outage = run.host == LOCAL_HOST
            && self
                .store
                .lock()
                .unwrap()
                .data
                .host_outages
                .contains_key(&self.herdr.session);
        let session = self.run_session(run);
        let gate = crate::run_controls::prompt_capability(
            run,
            &crate::run_controls::PromptInputs {
                // The head itself holds the queue; only other uncertain input counts here.
                unresolved_prompt: false,
                host_outage,
                host_offline: self.host_offline(run),
                endpoint: self
                    .endpoint_for_run(run)
                    .map(|_| ())
                    .map_err(|e| format!("{e:#}")),
                panes: Ok(panes),
                session: &session,
            },
        );
        if !gate.enabled {
            return Some(gate.reason);
        }
        let idle = self.prompt_pane(run, panes).is_some();
        (!idle).then(|| "Waiting for the run to be verified idle".to_string())
    }

    fn hold_owner_prompt(&self, run_id: &str, reason: &str) {
        let mut store = self.store.lock().unwrap();
        if let Some(head) = store.waiting_head(run_id) {
            store.note_delivery_wait(run_id, &head.request_id, reason);
        }
    }

    /// Why the pane could not be read at all: a named offline host for a remote
    /// run, otherwise the local Herdr outage.
    fn unobserved_reason(&self, run: &Run) -> String {
        if self.host_offline(run) {
            "Host offline: waiting for the spoke to reconnect".to_string()
        } else {
            "Host outage; waiting for Herdr".to_string()
        }
    }

    /// Send one claimed prompt to a remote run and settle it from evidence.
    /// The spoke journals the key before typing and never types it twice. A
    /// refusal that proves nothing was typed is `failed`. Anything else, such
    /// as a lost reply, asks the spoke what it journalled: a recorded success
    /// is `submitted`, and anything still uncertain is `unknown`. Never resent.
    async fn remote_prompt_outcome(
        &self,
        run: &Run,
        link: &Arc<Link>,
        request_id: &str,
        content: &str,
    ) -> (DeliveryState, String) {
        let endpoint = Herdr::Remote(link.clone());
        let error = match endpoint.owner_prompt(run, request_id, content).await {
            Ok(()) => {
                return (
                    DeliveryState::Submitted,
                    "Sent to the terminal; receipt is not confirmed".to_string(),
                )
            }
            Err(error) => error,
        };
        if let Some(detail) = nothing_sent(&error.kind) {
            return (DeliveryState::Failed, detail);
        }
        // The reply is lost or ambiguous. The journal on the spoke is the only
        // evidence; an absent entry is not proof, as the request may still arrive.
        match link.outcome(&Herdr::owner_prompt_key(request_id)).await {
            Ok(Outcome::Done(Ok(_))) => (
                DeliveryState::Submitted,
                "Sent to the terminal; the reply was lost but the spoke recorded the send"
                    .to_string(),
            ),
            Ok(Outcome::Done(Err(recorded))) => match nothing_sent(&recorded.kind) {
                Some(detail) => (DeliveryState::Failed, detail),
                None => (DeliveryState::Unknown, PROMPT_UNKNOWN.to_string()),
            },
            _ => (DeliveryState::Unknown, PROMPT_UNKNOWN.to_string()),
        }
    }

    /// A working turn seen after submission is the only delivery evidence.
    /// Observed means a verified matching instance of the recorded local
    /// conversation. Wake suppression (an unsettled control, an unresolved
    /// prompt) does not stop observation. `IdentityLost` means the recorded
    /// pane is gone, reused or reported under another pane ID, so a turn can
    /// never be proven.
    fn observe_prompt_delivery(
        &self,
        run: &Run,
        panes: &[Pane],
        snapshot_ms: u64,
    ) -> PaneObservation {
        let session = self.run_session(run);
        if run.archived_ms.is_some()
            || run.exited_ms.is_some()
            || self.host_offline(run)
            || run.herdr_session != session
            || self.endpoint_for_run(run).is_err()
        {
            return PaneObservation::Unobserved;
        }
        let pane = match crate::verify::matching_instance(run, panes, &session) {
            Ok(pane) => pane,
            Err(v) => {
                let pane_listed = panes
                    .iter()
                    .any(|p| Some(&p.pane_id) == run.pane_id.as_ref());
                return if !pane_listed
                    || matches!(
                        v.state,
                        crate::verify::VerificationState::Gone
                            | crate::verify::VerificationState::Reused
                    ) {
                    PaneObservation::IdentityLost
                } else {
                    PaneObservation::Unobserved
                };
            }
        };
        if pane.agent_status.as_deref() == Some("working") {
            if let Err(error) = self
                .store
                .lock()
                .unwrap()
                .mark_delivered(&run.id, snapshot_ms)
            {
                eprintln!("could not save prompt delivery: {error:#}");
            }
        }
        PaneObservation::Observed
    }

    /// Saved answers wake only a verified idle instance of the recorded session.
    /// Marking before input gives at-most-once submission even after a restart.
    fn wake_eligible(&self, run: &Run) -> bool {
        // Never type into a pane holding an owner prompt of unknown delivery,
        // or one that is being sent, awaiting its turn or still settling.
        let prompt_blocks = {
            let store = self.store.lock().unwrap();
            store.data.unresolved_prompt(&run.id)
                || store.input_settling(&run.id, crate::state::now_ms())
        };
        !prompt_blocks && run.host == LOCAL_HOST && self.prompt_eligible(run)
    }
    /// The run's own conversation can take typed input from the hub: running,
    /// pinned, unarchived, with a verified endpoint on its own host.
    fn prompt_eligible(&self, run: &Run) -> bool {
        run.archived_ms.is_none()
            && run.exited_ms.is_none()
            && !run.controls_unsettled()
            && self.endpoint_for_run(run).is_ok()
            && run.status == RunStatus::Running
            && run.herdr_session == self.run_session(run)
            && run.agent_session.is_some()
            && run.pane_id.is_some()
            && run.terminal_id.is_some()
    }
    /// The run's pane when it is a verified idle instance on its own host.
    fn prompt_pane(&self, run: &Run, panes: &[Pane]) -> Option<Pane> {
        if !self.prompt_eligible(run)
            || verify(run, panes, &self.run_session(run))
                .controls
                .is_empty()
        {
            return None;
        }
        panes
            .iter()
            .find(|p| {
                Some(&p.pane_id) == run.pane_id.as_ref()
                    && matches!(p.agent_status.as_deref(), Some("idle" | "done"))
            })
            .cloned()
    }
    fn wake_pane(&self, run: &Run, panes: &[Pane]) -> Option<Pane> {
        if !self.wake_eligible(run) || verify(run, panes, &self.herdr.session).controls.is_empty() {
            return None;
        }
        panes
            .iter()
            .find(|p| {
                Some(&p.pane_id) == run.pane_id.as_ref()
                    && matches!(p.agent_status.as_deref(), Some("idle" | "done"))
            })
            .cloned()
    }
    async fn wake_saved_answers(&self) {
        self.prune_wake_claim_failures();
        let pending: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .data
            .questions
            .iter()
            .filter(|q| {
                q.status == QuestionStatus::AnswerSaved
                    && q.wake_outcome.is_none()
                    && q.answered_ms
                        .is_some_and(|at| crate::state::now_ms().saturating_sub(at) > 1000)
            })
            .cloned()
            .collect();
        let mut snapshot = None;
        let mut woken = HashSet::new();
        for q in pending {
            if self.active_waits.lock().unwrap().contains_key(&q.id) || woken.contains(&q.run_id) {
                continue;
            }
            let Ok(run) = self.recorded_run(&q.run_id) else {
                continue;
            };
            if !self.wake_eligible(&run) {
                continue;
            }
            if snapshot.is_none() {
                snapshot = Some(self.herdr.panes().await);
            }
            let Some(Ok(panes)) = &snapshot else {
                continue;
            };
            if self.wake_pane(&run, panes).is_none() {
                continue;
            }
            // Scanning busy or ineligible answers never holds owner admission.
            // Once a wake is possible, re-observe under the same input gate as
            // trust and first prompts so another send cannot stale the evidence.
            let _guard = self.interactions.lock().await;
            let Ok(run) = self.recorded_run(&q.run_id) else {
                continue;
            };
            if !self.wake_eligible(&run) || self.active_waits.lock().unwrap().contains_key(&q.id) {
                continue;
            }
            let fresh = self.herdr.panes().await;
            snapshot = Some(fresh.clone());
            let Ok(panes) = fresh else {
                continue;
            };
            let Some(pane) = self.wake_pane(&run, &panes) else {
                continue;
            };
            {
                let mut store = self.store.lock().unwrap();
                if !store.question(&q.id).is_some_and(|current| {
                    current.status == QuestionStatus::AnswerSaved && current.wake_outcome.is_none()
                }) {
                    continue;
                }
                if let Err(error) = store.set_wake_outcome(&q.id, InputOutcome::Sending) {
                    self.log_wake_claim_failure(&q.id, &error);
                    continue;
                }
                // The claim saved: a later outage on this question logs again.
                self.wake_claim_failures_logged
                    .lock()
                    .unwrap()
                    .remove(&q.id);
            }
            woken.insert(run.id.clone());
            let prompt=format!("Drover saved the owner's answer to question {}. Call drover_get_answer with question_id \"{}\" to retrieve it; do not ask a new question.",q.id,q.id);
            let outcome = match self.herdr.prompt(&pane.pane_id, &prompt).await {
                Ok(()) => InputOutcome::Submitted,
                Err(_) => InputOutcome::DeliveryUnknown,
            };
            if let Err(error) = self.store.lock().unwrap().set_wake_outcome(&q.id, outcome) {
                eprintln!(
                    "could not save wake outcome {outcome:?}; kept in memory, disk still holds sending until the next save: {error:#}"
                );
            }
            snapshot = None;
        }
    }

    /// Log a failed `Sending` claim, once per question for this process: under
    /// a persistent save failure every tick would otherwise repeat it. Returns
    /// whether it was logged.
    fn log_wake_claim_failure(&self, question_id: &str, error: &anyhow::Error) -> bool {
        if !self
            .wake_claim_failures_logged
            .lock()
            .unwrap()
            .insert(question_id.to_string())
        {
            return false;
        }
        eprintln!(
            "could not save the wake claim for question {question_id}; the wake is skipped until saving works: {error:#}"
        );
        true
    }

    /// Forget the logged failure of every question that is no longer waiting
    /// for a wake claim (answered and delivered, deleted, or already claimed),
    /// so a second outage logs again and the set cannot grow without bound.
    fn prune_wake_claim_failures(&self) {
        let store = self.store.lock().unwrap();
        self.wake_claim_failures_logged
            .lock()
            .unwrap()
            .retain(|id| {
                store.question(id).is_some_and(|q| {
                    q.status == QuestionStatus::AnswerSaved && q.wake_outcome.is_none()
                })
            });
    }

    fn host_views(&self) -> Vec<HostView> {
        let local_outage = self
            .store
            .lock()
            .unwrap()
            .data
            .host_outages
            .get(&self.herdr.session)
            .cloned();
        let affected = |host: &str, session: &str, pin: &Option<String>| {
            self.store
                .lock()
                .unwrap()
                .data
                .runs
                .iter()
                .filter(|r| affected_by_outage(r, host, session, pin.as_deref()))
                .count()
        };
        let local_target = self.store.lock().unwrap().data.local_herdr_target.clone();
        let mut out = vec![HostView {
            id: LOCAL_HOST.into(),
            local: true,
            target: None,
            state: if local_outage.is_some() {
                HostState::Unreachable
            } else {
                HostState::Connected
            },
            detail: if local_outage.is_some() {
                "The local Herdr session is unavailable".into()
            } else {
                String::new()
            },
            spoke_id: None,
            herdr_session: self.herdr.session.clone(),
            herdr_target: local_target,
            last_seen_ms: None,
            down_since_ms: local_outage.as_ref().map(|o| o.started_ms),
            outage: 0,
            affected_runs: affected(LOCAL_HOST, &self.herdr.session, &None),
            warning: false,
        }];
        let links = self.remotes.lock().unwrap().clone();
        for (id, l) in &links {
            let st = l.status();
            let down = matches!(
                st.state,
                HostState::Unreachable | HostState::IdentityMismatch
            );
            let herdr_target = self
                .store
                .lock()
                .unwrap()
                .data
                .hosts
                .iter()
                .find(|h| h.id == *id)
                .and_then(|h| h.herdr_target.clone());
            out.push(HostView {
                id: id.clone(),
                local: false,
                target: Some(l.cfg.target.clone()),
                state: st.state,
                detail: st.detail,
                spoke_id: st.spoke_id,
                herdr_session: st.herdr_session.clone().unwrap_or_default(),
                herdr_target,
                last_seen_ms: st.last_seen_ms,
                down_since_ms: st.down_since_ms,
                outage: st.outage,
                affected_runs: affected(
                    id,
                    st.herdr_session.as_deref().unwrap_or_default(),
                    &l.pinned(),
                ),
                warning: down && st.dismissed_outage != Some(st.outage),
            });
        }
        out
    }

    fn control_proof(&self, run: &Run) -> Option<crate::run_controls::VersionProof> {
        self.client_versions.lock().unwrap().get(run)
    }
    async fn observe_mcp_client(
        &self,
        hello: crate::run_controls::ClientHello,
        peer_pid: u32,
        peer_uid: u32,
    ) -> Result<()> {
        let _guard = self.interactions.lock().await;
        let run = self.recorded_run(&hello.run_id)?;
        anyhow::ensure!(
            run.host == LOCAL_HOST && !run.adopted && run.exited_ms.is_none(),
            "No current launched local native instance"
        );
        let executable = self
            .mcp
            .exe
            .to_str()
            .context("Unparseable bridge executable path")?;
        // Check actual OS ancestry/foreground before a delayed startup handshake
        // may associate itself with the current native conversation.
        anyhow::ensure!(
            hello.bridge.pid == peer_pid
                && hello.bridge.uid == peer_uid
                && hello.bridge.parent == hello.native.pid
                && hello.native.native_kind() == Some(run.cli.as_str()),
            "Unverified native MCP peer"
        );
        hello.bridge.ensure_current()?;
        hello.native.ensure_foreground(executable)?;
        if run.agent_session.is_none() {
            self.capture_reporting_session(&run.id).await;
        }
        let run = self.recorded_run(&run.id)?;
        let endpoint = self.endpoint_for_run(&run)?;
        let mut panes = self
            .host_panes(&run.host)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        crate::continuation::candidate_frame(&run, &hello, &mut panes)?;
        matching_instance(&run, &panes, &endpoint.session())
            .map_err(|e| anyhow::anyhow!(e.reason))?;
        let mut store = self.store.lock().unwrap();
        self.validate_recorded_endpoint(&store.data, &run)?;
        let current = store
            .data
            .runs
            .iter()
            .find(|r| r.id == run.id)
            .context("unknown run")?;
        let proof = crate::run_controls::VersionProof::bind(
            hello, current, peer_pid, peer_uid, executable,
        )?;
        let native = crate::continuation::NativeSession {
            identity: proof.identity().clone(),
        };
        if current.native_session.as_ref() != Some(&native) {
            store.update_run(&run.id, |r| r.native_session = Some(native))?;
        }
        let mut versions = self.client_versions.lock().unwrap();
        versions.retain_runs(&store.data.runs);
        versions.observe(proof);
        Ok(())
    }
    async fn run_controls(&self, id: &str) -> Result<crate::run_controls::View> {
        let _guard = self.interactions.lock().await;
        self.run_controls_locked(id).await
    }
    fn control_capability(
        run: &Run,
        pane: Option<&Pane>,
        proof: Option<&crate::run_controls::VersionProof>,
        action: crate::run_controls::Action,
    ) -> crate::run_controls::Capability {
        // Native proof needs a live foreground CLI process, which no test has,
        // and native controls are measured on macOS only. Tests may enable a
        // control only where the real check, judged as on macOS, refused solely
        // for want of that proof; every other real reason stays.
        #[cfg(test)]
        if ENABLE_UNPROVEN_CONTROLS.get() {
            let capability =
                crate::run_controls::capability_on_platform(run, pane, proof, action, "macos");
            if !capability.enabled
                && pane.is_some()
                && capability.reason.contains("could not be verified")
            {
                return crate::run_controls::Capability {
                    enabled: true,
                    method: Some("test control".into()),
                    reason: "test control".into(),
                };
            }
            return capability;
        }
        crate::run_controls::capability(run, pane, proof, action)
    }
    async fn run_controls_locked(&self, id: &str) -> Result<crate::run_controls::View> {
        use crate::run_controls::{Action, Identity, View};
        let run = self.recorded_run(id)?;
        let panes = self.host_panes(&run.host).await;
        let run = self.record_run_observation(&run, &panes)?;
        let endpoint = self.endpoint_for_run(&run);
        let pane = endpoint
            .as_ref()
            .ok()
            .and_then(|endpoint| panes.as_ref().ok().map(|live| (endpoint, live)))
            .and_then(|(endpoint, live)| matching_instance(&run, live, &endpoint.session()).ok());
        // Recheck process/foreground after asynchronous pane observation. A
        // backgrounded old CLI must not leave even an enabled preview behind.
        let proof = self.control_proof(&run);
        let identity = proof
            .as_ref()
            .map(|p| p.identity().clone())
            .unwrap_or_else(|| Identity::of(&run, "unverified running process".into()));
        let claimed_work = claim_attention(&self.store.lock().unwrap().data, &run);
        let exited_approval_pending = run.pending_exited_approval();
        let native_request_pending = run.pending_native_approval();
        // An owner prompt whose delivery is unknown is uncertain input too.
        let (uncertain_prompt, exit_hold, interrupt_hold) = {
            let store = self.store.lock().unwrap();
            (
                store.data.unresolved_prompt(&run.id),
                store.settling_hold(&run.id, crate::state::now_ms()),
                store.data.typing_hold(&run.id),
            )
        };
        let gated = |action, hold: Option<crate::state::InputHold>| {
            if uncertain_prompt {
                return crate::run_controls::Capability {
                    enabled: false,
                    method: None,
                    reason: "Reconcile uncertain input before another control action".into(),
                };
            }
            let capability = Self::control_capability(&run, pane, proof.as_ref(), action);
            match hold {
                // No other input may be typed behind input that is still being
                // delivered or settling. Only a control that would otherwise be
                // available shows this reason; an exited, remote, unverified or
                // paneless run keeps its real one.
                Some(hold) if capability.enabled => crate::run_controls::Capability {
                    enabled: false,
                    method: None,
                    reason: hold.reason().into(),
                },
                _ => capability,
            }
        };
        let exit_unconfirmed = run.exit_unconfirmed(crate::state::now_ms());
        Ok(View {
            identity,
            interrupt: gated(Action::Interrupt, interrupt_hold),
            exit: gated(Action::Exit, exit_hold),
            attempts: run.control_actions,
            exited_ms: run.exited_ms,
            claimed_work,
            exited_approval_pending,
            native_request_pending,
            auto_close: run.auto_close,
            exit_unconfirmed,
        })
    }
    async fn confirm_control_running(
        &self,
        id: &str,
        request_id: &str,
        expected: crate::run_controls::Identity,
    ) -> Result<crate::run_controls::View> {
        let _guard = self.interactions.lock().await;
        let run = self.recorded_run(id)?;
        anyhow::ensure!(run.exited_ms.is_none(), "The agent was observed exited");
        let endpoint = self.endpoint_for_run(&run)?;
        let panes = self
            .host_panes(&run.host)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        self.endpoint_for_run(&run)?;
        matching_instance(&run, &panes, &endpoint.session())
            .map_err(|v| anyhow::anyhow!(v.reason))?;
        {
            let mut store = self.store.lock().unwrap();
            self.validate_recorded_endpoint(&store.data, &run)?;
            anyhow::ensure!(
                self.control_proof(&run).as_ref().map(|p| p.identity()) == Some(&expected),
                "Running native process/version proof changed before confirmation"
            );
            store.confirm_control_running(id, request_id, &expected)?;
        }
        self.run_controls_locked(id).await
    }
    async fn control_run(
        &self,
        id: &str,
        request_id: &str,
        action: crate::run_controls::Action,
        expected: crate::run_controls::Identity,
    ) -> Result<crate::run_controls::View> {
        let _guard = self.interactions.lock().await;
        self.control_run_locked(id, request_id, action, expected, None)
            .await
    }
    async fn control_run_locked(
        &self,
        id: &str,
        request_id: &str,
        action: crate::run_controls::Action,
        expected: crate::run_controls::Identity,
        auto_guard: Option<&crate::auto_close::Evaluation>,
    ) -> Result<crate::run_controls::View> {
        use crate::run_controls::{Action, Attempt, Identity, Outcome};
        let run = self.recorded_run(id)?;
        if let Some(previous) = run
            .control_actions
            .iter()
            .find(|a| a.request_id == request_id)
        {
            anyhow::ensure!(
                previous.action == action && previous.identity == expected,
                "control request ID is bound to a different payload"
            );
            return self.run_controls_locked(id).await;
        }
        let preview = self.run_controls_locked(id).await?;
        anyhow::ensure!(
            preview.identity == expected,
            "Run or CLI version changed; refresh before confirming"
        );
        let capability = match action {
            Action::Interrupt => preview.interrupt,
            Action::Exit => preview.exit,
        };
        anyhow::ensure!(capability.enabled, "{}", capability.reason);
        let attempt = Attempt {
            request_id: request_id.into(),
            action,
            identity: expected.clone(),
            method: capability
                .method
                .clone()
                .context("missing verified control method")?,
            outcome: Outcome::Sending,
            at_ms: crate::state::now_ms(),
            detail: "Intent saved before native input".into(),
            owner_confirmed_running_ms: None,
            observed_absent_ms: None,
        };
        {
            let mut store = self.store.lock().unwrap();
            self.validate_recorded_endpoint(&store.data, &run)?;
            store.begin_control(id, attempt)?;
        }
        if action == Action::Exit {
            self.answered.notify_waiters();
        }
        let mut delivery = ControlDelivery {
            store: &self.store,
            run_id: id,
            request_id,
            armed: true,
        };
        // Final fresh identity/state check after durable intent, immediately before input.
        let ready = async {
            let current = self.recorded_run(id)?;
            anyhow::ensure!(
                Identity::of(&current, expected.cli_version.clone())
                    .with_process(expected.process.clone())
                    == expected,
                "Run identity changed"
            );
            let auto_source = if auto_guard.is_some() {
                Some(self.auto_close_ticket(&current).await)
            } else {
                None
            };
            let endpoint = self.endpoint_for_run(&current)?;
            let panes = self
                .host_panes(&current.host)
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            self.endpoint_for_run(&current)?;
            let pane = matching_instance(&current, &panes, &endpoint.session())
                .map_err(|v| anyhow::anyhow!(v.reason))?;
            anyhow::ensure!(
                action != Action::Exit
                    || (matches!(pane.agent_status.as_deref(), Some("idle" | "done"))
                        && current.awaiting_owner.is_none()),
                "Agent is busy or showing a native approval; interrupt first"
            );
            anyhow::ensure!(
                action != Action::Interrupt || pane.agent_status.as_deref() == Some("working"),
                "The conversation is no longer working; interrupt was not sent"
            );
            anyhow::ensure!(
                self.control_proof(&current).as_ref().map(|p| p.identity()) == Some(&expected),
                "Running native process/version proof changed before input"
            );
            let auto_config = auto_guard.map(|_| self.settings.lock().unwrap().effective());
            let mut store = self.store.lock().unwrap();
            self.validate_recorded_endpoint(&store.data, &current)?;
            store
                .data
                .ensure_active_workstream(&current.workstream_id)?;
            let latest = store
                .data
                .runs
                .iter()
                .find(|r| r.id == id)
                .context("unknown run")?;
            anyhow::ensure!(
                Identity::of(latest, expected.cli_version.clone())
                    .with_process(expected.process.clone())
                    == expected
                    && (action.reaches_archived_run() || latest.archived_ms.is_none()),
                "Run changed after native observation"
            );
            if let Some(guard) = auto_guard {
                anyhow::ensure!(
                    action == Action::Exit
                        && !latest.auto_close.keep_open
                        && latest.auto_close.phase == crate::auto_close::Phase::Closing
                        && latest.auto_close.request_id.as_deref() == Some(request_id),
                    "Auto-close was cancelled or changed"
                );
                let mut candidate = latest.clone();
                candidate
                    .control_actions
                    .retain(|a| a.request_id != request_id);
                let source = auto_source
                    .context("Missing auto-close source check")?
                    .and_then(|evidence| {
                        anyhow::ensure!(
                            evidence
                                .as_ref()
                                .is_none_or(|e| Self::auto_close_evidence_current(&store.data, e)),
                            "Auto-close source changed before Exit"
                        );
                        Ok(evidence)
                    })
                    .map_err(|_| "Authoritative source unavailable or changed".into());
                // Defence in depth: the preview gate and the interactions lock
                // already cover this today. It re-judges every rule, including
                // the input hold, from the state read under this lock, so a
                // later change to either cannot let Exit type behind input.
                let fresh = crate::auto_close::evaluate(
                    &store.data,
                    &candidate,
                    Self::auto_close_enabled(
                        auto_config
                            .as_ref()
                            .context("Missing auto-close preferences")?,
                        &store.data,
                        &candidate,
                    ),
                    &capability,
                    Some(expected.clone()),
                    source,
                    store.input_settling(id, crate::state::now_ms()),
                    crate::state::now_ms(),
                );
                if !fresh.eligible() || !guard.same_context(&fresh) {
                    // The subsequent NotSent outcome must retain the actual
                    // final failed rules/source evidence, not an earlier pass.
                    let mut state = latest.auto_close.clone();
                    state.evaluation = Some(fresh);
                    store.set_auto_close(id, state)?;
                    anyhow::bail!("Auto-close rules, source or identity changed before Exit");
                }
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(error) = ready {
            self.store.lock().unwrap().settle_control(
                id,
                request_id,
                Outcome::NotSent,
                &format!("Refused before sending: {error}"),
            )?;
            delivery.armed = false;
            return self.run_controls_locked(id).await;
        }
        // Remote cells are deliberately disabled until native transport evidence exists.
        let result = match action {
            Action::Exit => {
                self.herdr
                    .prompt(
                        expected.pane_id.as_deref().context("missing pane")?,
                        "/exit",
                    )
                    .await
            }
            Action::Interrupt => {
                self.herdr
                    .send_keys(
                        expected.pane_id.as_deref().context("missing pane")?,
                        &["esc"],
                    )
                    .await
            }
        };
        self.store.lock().unwrap().settle_control(
            id,
            request_id,
            if result.is_ok() {
                Outcome::Submitted
            } else {
                Outcome::Uncertain
            },
            if result.is_ok() {
                "Native input submitted; receipt awaits observation"
            } else {
                "Native reply lost or refused after admission; never resend automatically"
            },
        )?;
        delivery.armed = false;
        self.run_controls_locked(id).await
    }

    /// Always reads the original registered authority; cached status alone never closes a run.
    async fn auto_close_ticket(
        &self,
        run: &Run,
    ) -> Result<Option<crate::auto_close::TicketEvidence>> {
        use crate::planning::RunSource;
        let Some(preview) = &run.source_preview else {
            return Ok(None);
        };
        let RunSource::Map {
            map_id,
            ticket,
            source,
            registration,
            ..
        } = &preview.source
        else {
            return Ok(None);
        };
        let map = self.refresh_map(map_id).await?;
        anyhow::ensure!(
            map.unavailable.is_none() && map.source == **registration,
            "Auto-close source registration is unavailable or changed"
        );
        let snapshot = map
            .snapshot
            .as_ref()
            .context("Auto-close source has no fresh snapshot")?;
        anyhow::ensure!(
            snapshot.checkout == source.checkout
                && Path::new(&snapshot.location) == Path::new(&source.checkout).join(&source.path),
            "Auto-close canonical source changed"
        );
        let row = snapshot
            .tickets
            .iter()
            .find(|row| row.number == *ticket)
            .context("Auto-close ticket disappeared")?;
        anyhow::ensure!(
            !row.content_hash.is_empty(),
            "Source host did not provide verified auto-close evidence"
        );
        Ok(Some(crate::auto_close::TicketEvidence {
            map_id: map_id.clone(),
            ticket: *ticket,
            authority: crate::planning::DecisionAuthority::for_map(&map)?,
            path: row.path.clone(),
            revision: snapshot.revision.clone(),
            content_hash: row.content_hash.clone(),
            status: row.status.clone(),
            has_answer: row.has_answer,
            review_before_close: row.review_before_close,
            observed_ms: crate::state::now_ms(),
        }))
    }
    fn auto_close_enabled(
        config: &crate::settings::Config,
        data: &crate::state::StateData,
        run: &Run,
    ) -> bool {
        data.workstreams
            .iter()
            .find(|w| w.id == run.workstream_id)
            .is_some_and(|w| config.auto_close(&w.project_id, &w.id))
    }
    fn auto_close_evidence_current(
        data: &crate::state::StateData,
        evidence: &crate::auto_close::TicketEvidence,
    ) -> bool {
        data.planning
            .maps
            .iter()
            .find(|m| m.id == evidence.map_id)
            .is_some_and(|map| {
                map.unavailable.is_none()
                    && evidence.authority.validate(map).is_ok()
                    && map.snapshot.as_ref().is_some_and(|snapshot| {
                        snapshot.revision == evidence.revision
                            && snapshot.tickets.iter().any(|row| {
                                row.number == evidence.ticket
                                    && row.path == evidence.path
                                    && row.content_hash == evidence.content_hash
                                    && row.status == evidence.status
                                    && row.has_answer == evidence.has_answer
                                    && row.review_before_close == evidence.review_before_close
                            })
                    })
            })
    }
    fn auto_close_evaluation(
        &self,
        id: &str,
        source: Result<Option<crate::auto_close::TicketEvidence>>,
        controls: Option<&crate::run_controls::View>,
    ) -> Result<crate::auto_close::Evaluation> {
        let config = self.settings.lock().unwrap().effective();
        let store = self.store.lock().unwrap();
        let run = store
            .data
            .runs
            .iter()
            .find(|r| r.id == id)
            .context("unknown run")?;
        let source = source
            .and_then(|evidence| {
                anyhow::ensure!(
                    evidence
                        .as_ref()
                        .is_none_or(|e| Self::auto_close_evidence_current(&store.data, e)),
                    "Auto-close source changed after reading"
                );
                Ok(evidence)
            })
            .map_err(|_| "Authoritative source unavailable or changed".into());
        let unknown = crate::run_controls::Capability {
            enabled: false,
            method: None,
            reason: "Native Exit has not been verified".into(),
        };
        Ok(crate::auto_close::evaluate(
            &store.data,
            run,
            Self::auto_close_enabled(&config, &store.data, run),
            controls.map(|c| &c.exit).unwrap_or(&unknown),
            controls.map(|c| c.identity.clone()),
            source,
            store.input_settling(&run.id, crate::state::now_ms()),
            crate::state::now_ms(),
        ))
    }
    fn record_auto_close_evaluation(
        &self,
        id: &str,
        evaluation: crate::auto_close::Evaluation,
    ) -> Result<Run> {
        let mut store = self.store.lock().unwrap();
        let run = store
            .data
            .runs
            .iter()
            .find(|r| r.id == id)
            .context("unknown run")?
            .clone();
        let mut state = run.auto_close.clone();
        if state.observe(evaluation, crate::state::now_ms()) {
            store.set_auto_close(id, state)
        } else {
            Ok(run)
        }
    }
    fn reconcile_auto_close_attempt(&self, id: &str) -> Result<Run> {
        let mut store = self.store.lock().unwrap();
        let run = store
            .data
            .runs
            .iter()
            .find(|r| r.id == id)
            .context("unknown run")?
            .clone();
        let mut state = run.auto_close.clone();
        if let Some(attempt) = state.request_id.as_ref().and_then(|request| {
            run.control_actions
                .iter()
                .find(|a| &a.request_id == request)
        }) {
            if state.observe_attempt(attempt, crate::state::now_ms()) {
                return store.set_auto_close(id, state);
            }
        }
        Ok(run)
    }
    async fn auto_close_tick(&self) {
        let ids: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .filter(|run| {
                run.archived_ms.is_none()
                    && (run.completed_ms.is_some() || !run.auto_close.decisions.is_empty())
            })
            .map(|run| run.id.clone())
            .collect();
        self.auto_close_graces
            .lock()
            .unwrap()
            .retain(|id, _| ids.contains(id));
        for id in ids {
            if let Err(error) = self.auto_close_observe(&id).await {
                eprintln!("Auto-close observation could not be saved: {error:#}");
            }
        }
    }
    async fn auto_close_observe(&self, id: &str) -> Result<()> {
        use crate::auto_close::Phase;
        let run = self.reconcile_auto_close_attempt(id)?;
        if run.auto_close.keep_open
            || (run.auto_close.request_id.is_some()
                && matches!(
                    run.auto_close.phase,
                    Phase::Closing | Phase::Closed | Phase::Uncertain | Phase::NotClosed
                ))
        {
            return Ok(());
        }
        let preliminary = self.auto_close_evaluation(id, Ok(None), None)?;
        let base_passes = preliminary
            .rules
            .iter()
            .all(|r| r.passed || matches!(r.name.as_str(), "source_available" | "verified_exit"));
        let source = if base_passes {
            self.auto_close_ticket(&run).await
        } else {
            Ok(None)
        };
        let source =
            source.map_err(|_| anyhow::anyhow!("Authoritative source unavailable or changed"));
        let evaluated = self.auto_close_evaluation(
            id,
            source
                .as_ref()
                .map(Clone::clone)
                .map_err(|_| anyhow::anyhow!("Authoritative source unavailable or changed")),
            None,
        )?;
        let policy_passes = evaluated
            .rules
            .iter()
            .all(|r| r.passed || r.name == "verified_exit");
        let evaluation = if policy_passes {
            let controls = self.run_controls(id).await?;
            self.auto_close_evaluation(id, source, Some(&controls))?
        } else {
            evaluated
        };
        let run = self.record_auto_close_evaluation(id, evaluation)?;
        if run.auto_close.phase == Phase::Grace && self.auto_close_grace_due(&run) {
            self.auto_close_execute(
                id,
                run.auto_close
                    .started_ms
                    .context("missing auto-close grace")?,
            )
            .await?;
        }
        Ok(())
    }
    fn auto_close_grace_due(&self, run: &Run) -> bool {
        let Some(started) = run.auto_close.started_ms else {
            return false;
        };
        let mut clocks = self.auto_close_graces.lock().unwrap();
        let clock = clocks
            .entry(run.id.clone())
            .or_insert_with(|| (started, tokio::time::Instant::now()));
        if clock.0 != started {
            *clock = (started, tokio::time::Instant::now());
        }
        clock.1.elapsed() >= Duration::from_millis(crate::auto_close::GRACE_MS)
    }
    async fn keep_auto_close_open(&self, id: &str, expected_started_ms: u64) -> Result<Run> {
        let _guard = self.interactions.lock().await;
        let mut store = self.store.lock().unwrap();
        let run = store
            .data
            .runs
            .iter()
            .find(|r| r.id == id)
            .context("unknown run")?;
        let mut state = run.auto_close.clone();
        state.keep_open(expected_started_ms, crate::state::now_ms())?;
        store.set_auto_close(id, state)
    }
    async fn auto_close_execute(&self, id: &str, expected_started_ms: u64) -> Result<Run> {
        let _guard = self.interactions.lock().await;
        let run = self.recorded_run(id)?;
        let source = self.auto_close_ticket(&run).await;
        let controls = self.run_controls_locked(id).await?;
        let evaluation = self.auto_close_evaluation(id, source, Some(&controls))?;
        let prepared = {
            let mut store = self.store.lock().unwrap();
            let current = store
                .data
                .runs
                .iter()
                .find(|r| r.id == id)
                .context("unknown run")?;
            let mut state = current.auto_close.clone();
            if let Err(error) =
                state.begin_closing(expected_started_ms, &evaluation, crate::state::now_ms())
            {
                // A refused stale Close now also cancels an existing stale grace.
                state.observe(evaluation.clone(), crate::state::now_ms());
                store.set_auto_close(id, state)?;
                return Err(error);
            }
            store.set_auto_close(id, state)?
        };
        let request = prepared
            .auto_close
            .request_id
            .clone()
            .context("missing auto-close request")?;
        let identity = evaluation
            .identity
            .clone()
            .context("missing verified auto-close identity")?;
        let result = self
            .control_run_locked(
                id,
                &request,
                crate::run_controls::Action::Exit,
                identity,
                Some(&evaluation),
            )
            .await;
        if result.is_err() {
            // If admission stopped before recording a control intent, no input was sent.
            let mut store = self.store.lock().unwrap();
            let current = store
                .data
                .runs
                .iter()
                .find(|r| r.id == id)
                .context("unknown run")?;
            if !current
                .control_actions
                .iter()
                .any(|a| a.request_id == request)
            {
                let mut state = current.auto_close.clone();
                state.refused_before_intent(crate::state::now_ms());
                store.set_auto_close(id, state)?;
            }
        }
        self.reconcile_auto_close_attempt(id)
    }

    /// Why this run's process cannot be verified, from records and the snapshot
    /// already read. Makes no Herdr or remote call.
    fn stale_kind(&self, run: &Run, panes: &Result<Vec<Pane>, HerdrError>) -> Option<StaleKind> {
        if !(run.status == RunStatus::Running || run.start_refused_before_input) {
            return None;
        }
        let recorded = run.herdr_target.as_ref()?;
        if run.host == LOCAL_HOST {
            if *recorded != self.herdr.target() {
                return Some(StaleKind::TargetChanged);
            }
            return panes
                .as_ref()
                .err()
                .is_some_and(|e| e.kind == crate::herdr::SERVER_NOT_RUNNING)
                .then_some(StaleKind::SessionUnreachable);
        }
        // Only a spoke that is gone or rebound, or a connected spoke now on another
        // target, makes a remote run unverifiable. A momentary disconnect, or a
        // connected spoke reporting no target, proves nothing.
        let link = self.remotes.lock().unwrap().get(&run.host).cloned();
        let Some(link) = link else {
            return Some(StaleKind::SpokeUnreachable);
        };
        if run.spoke_id.is_none() || run.spoke_id != link.pinned() {
            return Some(StaleKind::SpokeUnreachable);
        }
        if !link.is_connected() {
            return None;
        }
        match link.status().herdr_target {
            Some(current) if current != *recorded => Some(StaleKind::TargetChanged),
            _ => None,
        }
    }

    fn current_session_label(&self, run: &Run) -> String {
        if run.host == LOCAL_HOST {
            return self.herdr.session.clone();
        }
        self.remotes
            .lock()
            .unwrap()
            .get(&run.host)
            .filter(|link| link.is_connected())
            .and_then(|link| link.status().herdr_session)
            .unwrap_or_else(|| "unreachable".into())
    }

    fn stale_notice(
        &self,
        run: &Run,
        panes: &Result<Vec<Pane>, HerdrError>,
    ) -> Option<StaleNotice> {
        if run.archived_ms.is_some() {
            return None;
        }
        let kind = self.stale_kind(run, panes)?;
        let recorded = run.herdr_target.as_ref()?.session.clone();
        let current = self.current_session_label(run);
        let (reason, probe) = match kind {
            StaleKind::TargetChanged => (
                format!("Recorded Herdr session '{recorded}' is not the current target '{current}'"),
                "Not checked yet; a read-only snapshot of the recorded session is taken when you archive".to_string(),
            ),
            StaleKind::SessionUnreachable => (
                format!("Recorded Herdr session '{recorded}' is not running (server_not_running)"),
                "recorded session not running".to_string(),
            ),
            StaleKind::SpokeUnreachable => (
                format!("The spoke for host '{}' is unreachable", run.host),
                SPOKE_NOT_CHECKED.to_string(),
            ),
        };
        Some(StaleNotice {
            kind,
            recorded_session: recorded,
            current_target: current,
            reason,
            probe,
            holds_claim: run.holds_ticket_claim(),
            actions: vec![
                "Archive unverified: changes Drover's records only; a process may still be running"
                    .into(),
                "Close the pane yourself in Herdr if you want the process gone".into(),
            ],
        })
    }

    /// Read-only evidence for archiving a run without verifying its process.
    /// `Ok(None)` means the run is verifiable and the normal checks apply.
    /// An error means a live matching pane was seen, which no acknowledgement
    /// overrides. Never sends input to or closes any pane.
    async fn stale_evidence(&self, run: &Run) -> Result<Option<crate::state::UnverifiedArchive>> {
        let panes = if run.host == LOCAL_HOST {
            self.host_panes(&run.host).await
        } else {
            // A remote run is never probed from here; no remote call is made.
            Err(HerdrError {
                kind: "host_unreachable".into(),
                message: SPOKE_NOT_CHECKED.into(),
            })
        };
        let Some(kind) = self.stale_kind(run, &panes) else {
            if let (LOCAL_HOST, Err(e)) = (run.host.as_str(), &panes) {
                anyhow::bail!(
                    "the current Herdr state is unknown ({}); retry when it answers",
                    e.message
                );
            }
            return Ok(None);
        };
        let recorded = run
            .herdr_target
            .as_ref()
            .context("run target is uncertain; no fallback was attempted")?
            .session
            .clone();
        let probe = match kind {
            StaleKind::SpokeUnreachable => SPOKE_NOT_CHECKED.to_string(),
            StaleKind::SessionUnreachable => "recorded session not running".to_string(),
            StaleKind::TargetChanged if run.host != LOCAL_HOST => {
                "not checked: the recorded session is on another target of a remote host".into()
            }
            StaleKind::TargetChanged => {
                match self.herdr.snapshot_probe(&recorded).snapshot().await {
                    Ok(seen) => match matching_instance(run, &seen, &recorded) {
                        Ok(_) => anyhow::bail!(
                            "live pane. The recorded session '{recorded}' still shows this run's pane; open the pane to finish or exit it"
                        ),
                        Err(v) if v.terminal_absent => {
                            "terminal absent from the recorded session".into()
                        }
                        Err(v) => anyhow::bail!(
                            "reconcile run identity first: the recorded session '{recorded}' still shows this terminal ({})",
                            v.reason
                        ),
                    },
                    Err(e) if e.kind == crate::herdr::SERVER_NOT_RUNNING => {
                        "recorded session not running".into()
                    }
                    Err(e) => anyhow::bail!(
                        "the recorded session '{recorded}' could not be read ({}), so Drover cannot tell whether its pane is gone; retry when it answers",
                        e.kind
                    ),
                }
            }
        };
        Ok(Some(crate::state::UnverifiedArchive {
            kind: kind.as_str().into(),
            recorded_session: recorded,
            current_target: self.current_session_label(run),
            probe,
            at_ms: crate::state::now_ms(),
        }))
    }

    /// Verify terminal absence or an explicitly allowed durably exited shell.
    async fn check_terminal_absence(&self, run: &Run, absence: TerminalAbsence) -> Result<()> {
        anyhow::ensure!(
            run.terminal_id.is_some(),
            "no terminal was recorded for this run"
        );
        let endpoint = self.endpoint_for_run(run)?;
        let panes = self
            .host_panes(&run.host)
            .await
            .map_err(|e| anyhow::anyhow!("host state unknown: {}", e.message))?;
        let session = endpoint.session();
        match matching_instance(run, &panes, &session) {
            Ok(_) => anyhow::bail!("live pane. Open the pane to finish or exit it"),
            Err(v) if v.terminal_absent => Ok(()),
            Err(_)
                if matches!(absence, TerminalAbsence::GoneOrExitedShell)
                    && run.exited_ms.is_some()
                    && crate::verify::cli_absent_in_recorded_terminal(run, &panes, &session) =>
            {
                Ok(())
            }
            // A refused start left an idle shell; an agent started in it blocks.
            Err(_)
                if matches!(absence, TerminalAbsence::GoneOrExitedShell)
                    && crate::verify::idle_shell_in_recorded_terminal(run, &panes, &session) =>
            {
                Ok(())
            }
            Err(v) => anyhow::bail!("reconcile run identity first: {}", v.reason),
        }
    }

    async fn archive_run(&self, id: &str, anyway: bool) -> Result<Run> {
        let release_pending = {
            let store = self.store.lock().unwrap();
            let run = store
                .data
                .runs
                .iter()
                .find(|r| r.id == id)
                .context("unknown run")?;
            run.proven_never_started() && run.source_release_pending()
        };
        let mut permanent = None;
        if release_pending {
            // Hiding the run would hide the retained-claim diagnostic with it.
            if let ReleaseOutcome::Retained {
                message,
                permanent: true,
            } = self.release_failed_source(id).await
            {
                permanent = Some(message);
            }
        }
        // A refused start left an idle shell tab: archiving must not hide an
        // agent someone started in it.
        let refused = self
            .store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .find(|r| r.id == id)
            .filter(|r| r.start_refused_before_input && r.archived_ms.is_none())
            .cloned();
        if let Some(run) = refused {
            self.check_terminal_absence(&run, TerminalAbsence::GoneOrExitedShell)
                .await
                .map_err(|error| anyhow::anyhow!("Archive refused: {error:#}"))?;
        }
        let run = {
            let mut store = self.store.lock().unwrap();
            let run = store
                .data
                .runs
                .iter()
                .find(|r| r.id == id)
                .context("unknown run")?;
            if run.proven_never_started() {
                if run.source_release_pending() {
                    let Some(reason) = permanent else {
                        anyhow::bail!(
                            "Archive refused: the ticket claim has not been released yet. {}",
                            run.detail
                        );
                    };
                    anyhow::ensure!(
                        anyway,
                        "Archive refused: the ticket claim cannot be released ({reason}). Choose Archive anyway to abandon the claim; the ticket stays claimed in its map until you free it there"
                    );
                    // The owner's explicit choice: record it, then archive.
                    let previous = run.clone();
                    store.update_run(id, |r| {
                        r.claim_abandoned = true;
                        r.detail = format!(
                            "{} Claim abandoned by owner: {reason}",
                            without_release_diagnostic(&r.detail)
                        );
                    })?;
                    return match store.set_run_archived(id, true, anyway) {
                        Ok(run) => Ok(run),
                        Err(error) => {
                            let _ = store.update_run(id, |r| *r = previous);
                            Err(error)
                        }
                    };
                }
                return store.set_run_archived(id, true, anyway);
            }
            run.clone()
        };
        if run.archived_ms.is_some() {
            return Ok(run);
        }
        anyhow::ensure!(
            run.status == RunStatus::Running,
            "Archive refused: run state is unknown or not reconciled"
        );
        if let Err(error) = self
            .check_terminal_absence(&run, TerminalAbsence::GoneOrExitedShell)
            .await
        {
            anyhow::bail!("Archive refused: {error:#}{}", self.stale_hint(&run).await);
        }
        let _guard = self.interactions.lock().await;
        // A host rebind during the read cannot establish absence for the old spoke.
        self.endpoint_for_run(&run)?;
        // Re-read under the state lock after the asynchronous host check. Questions
        // arriving during that check must still block the archive.
        let mut store = self.store.lock().unwrap();
        Self::recheck_run_identity(&store, &run)?;
        self.validate_recorded_endpoint(&store.data, &run)?;
        store.set_run_archived(id, true, anyway)
    }

    /// After a verified Exit: close the run's pane once, then archive the run
    /// unless an archive blocker applies. The pane close is saved before it is
    /// attempted and is never repeated, whatever its outcome; an archived run
    /// stays archived and sheds its unverified mark.
    pub(crate) async fn finish_exits(&self) {
        use crate::state::PaneClose;
        let ids: Vec<String> = {
            let now = crate::state::now_ms();
            let store = self.store.lock().unwrap();
            store
                .data
                .runs
                .iter()
                .filter(|r| {
                    // Only a recent exit is finished here: closing the panes of runs
                    // exited long ago, before this existed, is never Drover's call.
                    r.exit_closure.is_none()
                        && r.host == LOCAL_HOST
                        && r.exited_ms
                            .is_some_and(|t| now.saturating_sub(t) < EXIT_FINISH_WINDOW_MS)
                        && r.closed_by_exit()
                })
                .map(|r| r.id.clone())
                .collect()
        };
        self.settle_stale_closings().await;
        if ids.is_empty() {
            return;
        }
        // One snapshot serves the whole tick. An unreadable one proves nothing:
        // nothing is closed or recorded, and the next poll looks again.
        let Ok(panes) = self.herdr.panes().await else {
            return;
        };
        for id in ids {
            let guard = self.interactions.lock().await;
            let Ok(run) = self.recorded_run(&id) else {
                continue;
            };
            if run.exit_closure.is_some() || !run.closed_by_exit() {
                continue;
            }
            if run.auto_close.phase == crate::auto_close::Phase::Grace {
                let _ = self.store.lock().unwrap().update_run(&id, |r| {
                    r.auto_close.cancel_for_exit(crate::state::now_ms());
                });
            }
            // An auto-close Exit settles to Closed here: archiving takes the run out of the tick.
            let _ = self.reconcile_auto_close_attempt(&id);
            if self.endpoint_for_run(&run).is_err() {
                continue;
            }
            let pane = run
                .pane_id
                .as_deref()
                .and_then(|id| panes.iter().find(|p| p.pane_id == id));
            let (closed, detail) = match pane {
                None => (PaneClose::Closed, "The pane was already gone".to_string()),
                Some(pane) if pane.terminal_id.is_none() || pane.terminal_id != run.terminal_id => {
                    (
                        PaneClose::Failed,
                        "The pane now holds a different terminal; it was not closed".to_string(),
                    )
                }
                Some(_) => {
                    match self.store.lock().unwrap().begin_exit_closure(&id) {
                        Ok(true) => {}
                        Ok(false) => continue,
                        Err(error) => {
                            eprintln!("could not record the pane close: {error:#}");
                            continue;
                        }
                    }
                    match self
                        .herdr
                        .close_pane(run.pane_id.as_deref().unwrap_or_default())
                        .await
                    {
                        Ok(()) => (PaneClose::Closed, "Closed after a verified Exit".into()),
                        Err(error) => (
                            PaneClose::Failed,
                            format!(
                                "Pane still open or unconfirmed: check Herdr and close it there ({})",
                                error.message
                            ),
                        ),
                    }
                }
            };
            drop(guard);
            let blocked = if closed != PaneClose::Closed {
                Some(detail.clone())
            } else if run.archived_ms.is_some() {
                None
            } else {
                let anyway = !(run.proven_never_started() && run.source_release_pending());
                self.archive_run(&id, anyway)
                    .await
                    .err()
                    .map(|error| format!("{error:#}"))
            };
            let saved = self
                .store
                .lock()
                .unwrap()
                .settle_exit_closure(&id, closed, &detail, blocked);
            if let Err(error) = saved {
                eprintln!("could not record the pane close outcome: {error:#}");
            }
        }
    }

    /// A `Closing` record older than a minute means the hub stopped mid-call.
    /// Read the pane once, never close it again, and record what was seen.
    async fn settle_stale_closings(&self) {
        use crate::state::PaneClose;
        let stale: Vec<Run> = {
            let now = crate::state::now_ms();
            let store = self.store.lock().unwrap();
            store
                .data
                .runs
                .iter()
                .filter(|r| {
                    r.host == LOCAL_HOST
                        && r.exit_closure.as_ref().is_some_and(|c| {
                            c.pane == PaneClose::Closing && now.saturating_sub(c.at_ms) > 60_000
                        })
                })
                .cloned()
                .collect()
        };
        for run in stale {
            let Ok(panes) = self.herdr.panes().await else {
                continue;
            };
            let gone = run
                .pane_id
                .as_deref()
                .is_none_or(|id| !panes.iter().any(|p| p.pane_id == id));
            let (pane, detail) = if gone {
                (
                    PaneClose::Closed,
                    "The pane is gone (the close was interrupted)",
                )
            } else {
                (
                    PaneClose::Failed,
                    "Pane still open: the close was interrupted; close it in Herdr",
                )
            };
            let _ = self.store.lock().unwrap().settle_exit_closure(
                &run.id,
                pane,
                detail,
                (!gone).then(|| detail.to_string()),
            );
        }
    }

    /// What the owner can do about a run whose process cannot be verified.
    async fn stale_hint(&self, run: &Run) -> String {
        let panes = if run.host == LOCAL_HOST {
            self.host_panes(&run.host).await
        } else {
            Err(HerdrError {
                kind: "host_unreachable".into(),
                message: SPOKE_NOT_CHECKED.into(),
            })
        };
        match self.stale_notice(run, &panes) {
            Some(notice) => format!(
                ". {}; Archive unverified changes Drover's records only, and a process may still be running",
                notice.reason
            ),
            None => String::new(),
        }
    }

    /// Archive a run whose target or session cannot be verified, after the
    /// owner acknowledged that a process may still be running. Evidence is one
    /// read-only snapshot; no input is sent to and no pane is closed.
    async fn archive_run_unverified(&self, id: &str) -> Result<Run> {
        let run = self.recorded_run(id)?;
        if run.archived_ms.is_some() {
            return Ok(run);
        }
        anyhow::ensure!(
            run.status == RunStatus::Running || run.start_refused_before_input,
            "Archive refused: run state is unknown or not reconciled"
        );
        let _guard = self.interactions.lock().await;
        let evidence = self
            .stale_evidence(&run)
            .await
            .map_err(|error| anyhow::anyhow!("Archive refused: {error:#}"))?
            .context(
                "Archive refused: this run can be verified; use Archive instead of Archive unverified",
            )?;
        let mut store = self.store.lock().unwrap();
        Self::recheck_run_identity(&store, &run)?;
        store.set_run_archived_unverified(id, true, true, Some(evidence))
    }

    fn recheck_run_identity(store: &Store, run: &Run) -> Result<()> {
        let current = store
            .data
            .runs
            .iter()
            .find(|r| r.id == run.id)
            .context("unknown run")?;
        anyhow::ensure!(
            current.status == run.status
                && current.pane_id == run.pane_id
                && current.terminal_id == run.terminal_id
                && current.agent_session == run.agent_session
                && current.host == run.host
                && current.spoke_id == run.spoke_id
                && current.herdr_session == run.herdr_session
                && current.herdr_target == run.herdr_target,
            "Run identity changed during terminal absence check; refresh and reconcile first"
        );
        Ok(())
    }

    async fn dismiss_question_batch(
        &self,
        batch_id: &str,
    ) -> Result<crate::state::QuestionBatchView> {
        let run_id = {
            let store = self.store.lock().unwrap();
            let batch = store
                .data
                .question_batches
                .iter()
                .find(|b| b.id == batch_id)
                .context("unknown batch")?;
            let open = batch
                .question_ids
                .iter()
                .any(|id| store.question(id).is_some_and(|q| q.status.is_open()));
            if !open {
                // Already closed: the store reports a batch closed by dismissal
                // and refuses one with nothing to dismiss, without any proof.
                drop(store);
                return self.store.lock().unwrap().dismiss_question_batch(batch_id);
            }
            batch.run_id.clone()
        };
        let run = self.recorded_run(&run_id)?;
        self.check_terminal_absence(&run, TerminalAbsence::Gone)
            .await
            .map_err(|error| anyhow::anyhow!("Dismiss refused: {error:#}"))?;
        let _guard = self.interactions.lock().await;
        self.endpoint_for_run(&run)?;
        let view = {
            let mut store = self.store.lock().unwrap();
            Self::recheck_run_identity(&store, &run)?;
            self.validate_recorded_endpoint(&store.data, &run)?;
            store.dismiss_question_batch(batch_id)?
        };
        self.answered.notify_waiters();
        Ok(view)
    }

    async fn dismiss_question(&self, id: &str) -> Result<Question> {
        let run_id = {
            let store = self.store.lock().unwrap();
            let question = store.question(id).context("unknown question")?;
            if question.status == QuestionStatus::Dismissed {
                return Ok(question.clone());
            }
            anyhow::ensure!(question.status.is_open(), "question was already delivered");
            question.run_id.clone()
        };
        let run = self.recorded_run(&run_id)?;
        self.check_terminal_absence(&run, TerminalAbsence::Gone)
            .await
            .map_err(|error| anyhow::anyhow!("Dismiss refused: {error:#}"))?;
        let _guard = self.interactions.lock().await;
        self.endpoint_for_run(&run)?;
        let question = {
            let mut store = self.store.lock().unwrap();
            Self::recheck_run_identity(&store, &run)?;
            self.validate_recorded_endpoint(&store.data, &run)?;
            store.dismiss_question(id)?
        };
        self.answered.notify_waiters();
        Ok(question)
    }

    /// Proves the recorded terminal is gone or an exited shell. The reason is
    /// neutral: each caller (archive, resume, deletion) names its own action.
    async fn verify_archive_absence(&self, run: &Run) -> Result<()> {
        // Scope actions still verify the recorded endpoint for failed runs with
        // no pane identity. Partial tab creation needs reconciliation.
        if run.proven_never_started() && run.pane_id.is_none() && run.terminal_id.is_none() {
            self.endpoint_for_run(run)?;
            self.host_panes(&run.host)
                .await
                .map_err(|e| anyhow::anyhow!("host state unknown: {}", e.message))?;
            self.endpoint_for_run(run)?;
            return Ok(());
        }
        // A start refused before input has a recorded idle shell tab; it is
        // verified like any other terminal, so a later agent there blocks.
        anyhow::ensure!(
            run.status == RunStatus::Running || run.start_refused_before_input,
            "run state is unknown or not reconciled"
        );
        self.check_terminal_absence(run, TerminalAbsence::GoneOrExitedShell)
            .await?;
        self.endpoint_for_run(run)?;
        Ok(())
    }

    /// Called while the final Store lock is held, closing the gap between
    /// asynchronous absence reads and the atomic archive transaction.
    fn validate_recorded_endpoint(&self, data: &crate::state::StateData, run: &Run) -> Result<()> {
        let configured = if run.host == LOCAL_HOST {
            data.local_herdr_target.as_ref()
        } else {
            let record = data
                .hosts
                .iter()
                .find(|h| h.id == run.host)
                .context("archive host disappeared")?;
            let link = self
                .remotes
                .lock()
                .unwrap()
                .get(&run.host)
                .cloned()
                .context("archive host unavailable")?;
            anyhow::ensure!(
                run.spoke_id.is_some()
                    && record.spoke_id == run.spoke_id
                    && link.pinned() == run.spoke_id
                    && link.is_connected(),
                "Run host identity or connection changed; reconcile first"
            );
            anyhow::ensure!(
                link.status().herdr_target.as_ref() == run.herdr_target.as_ref(),
                "Run live host target changed"
            );
            record.herdr_target.as_ref()
        };
        anyhow::ensure!(
            configured.is_some() && configured == run.herdr_target.as_ref(),
            "Run configured host target changed; reconcile first"
        );
        if run.host == LOCAL_HOST {
            anyhow::ensure!(
                configured == Some(&self.herdr.target()),
                "Run local endpoint changed"
            );
        }
        Ok(())
    }

    async fn set_scope_archived(
        &self,
        scope: &crate::lifecycle::Scope,
        archived: bool,
        anyway: bool,
    ) -> Result<Vec<crate::lifecycle::ArchiveBlocker>> {
        self.set_scope_archived_with(scope, archived, anyway, false)
            .await
    }

    /// `acknowledged` is the owner's choice to archive runs whose process cannot
    /// be verified. It never covers a live matching pane or a pending question.
    async fn set_scope_archived_with(
        &self,
        scope: &crate::lifecycle::Scope,
        archived: bool,
        anyway: bool,
        acknowledged: bool,
    ) -> Result<Vec<crate::lifecycle::ArchiveBlocker>> {
        let _guard = self.interactions.lock().await;
        let runs = {
            let mut store = self.store.lock().unwrap();
            // Repeated requests reconcile the recorded action without a fresh mutation.
            if store.data.scope_archive(scope)?.is_some() == archived {
                store.set_scope_archived(scope, archived, anyway, &[])?;
                return Ok(Vec::new());
            }
            store.data.scope_runs(scope)?
        };
        let mut blockers = Vec::new();
        let mut unverified = BTreeMap::new();
        if archived {
            for run in &runs {
                let Err(error) = self.verify_archive_absence(run).await else {
                    continue;
                };
                if acknowledged {
                    match self.stale_evidence(run).await {
                        Ok(Some(evidence)) => {
                            unverified.insert(run.id.clone(), evidence);
                            continue;
                        }
                        Ok(None) => {}
                        Err(live) => {
                            blockers.push(crate::lifecycle::ArchiveBlocker {
                                run_id: run.id.clone(),
                                reason: format!("Archive refused: {live:#}"),
                            });
                            continue;
                        }
                    }
                }
                blockers.push(crate::lifecycle::ArchiveBlocker {
                    run_id: run.id.clone(),
                    reason: format!("Archive refused: {error:#}{}", self.stale_hint(run).await),
                });
            }
        }
        let mut store = self.store.lock().unwrap();
        if archived {
            // The absence check already named any run it refused; the endpoint
            // check would only repeat that reason for the same run.
            let refused: HashSet<String> = blockers.iter().map(|b| b.run_id.clone()).collect();
            blockers.extend(store.data.archive_pending_blockers_with(
                &store.data.scope_runs(scope)?,
                anyway,
                &unverified,
            ));
            for run in runs
                .iter()
                .filter(|r| !unverified.contains_key(&r.id) && !refused.contains(&r.id))
            {
                if let Err(error) = self.validate_recorded_endpoint(&store.data, run) {
                    blockers.push(crate::lifecycle::ArchiveBlocker {
                        run_id: run.id.clone(),
                        reason: error.to_string(),
                    });
                }
            }
        }
        if !blockers.is_empty() {
            return Ok(blockers);
        }
        store.set_scope_archived_unverified(scope, archived, anyway, &runs, &unverified)?;
        Ok(Vec::new())
    }

    /// Collect every known native blocker before taking the final state lock.
    ///
    /// A run archived without verification stays unverifiable: its recorded
    /// session is still read-only evidence, and a live matching pane blocks
    /// deletion. The returned IDs are runs whose endpoint is still unverifiable.
    async fn deletion_absence_blockers(
        &self,
        runs: &[Run],
    ) -> (Vec<crate::deletion::Blocker>, HashSet<String>) {
        let mut blockers = Vec::new();
        let mut unverifiable = HashSet::new();
        for run in runs {
            let Err(error) = self.verify_archive_absence(run).await else {
                continue;
            };
            if self
                .store
                .lock()
                .unwrap()
                .data
                .unverified_archives
                .contains_key(&run.id)
            {
                match self.stale_evidence(run).await {
                    Ok(Some(_)) => {
                        unverifiable.insert(run.id.clone());
                        continue;
                    }
                    Ok(None) => {}
                    Err(live) => {
                        blockers.push(crate::deletion::Blocker::run(run, live));
                        continue;
                    }
                }
            }
            blockers.push(crate::deletion::Blocker::run(
                run,
                anyhow::anyhow!("{error:#}"),
            ));
        }
        (blockers, unverifiable)
    }
    fn validate_deletion_records(
        &self,
        data: &crate::state::StateData,
        target: &crate::deletion::Target,
        runs: &[Run],
        (mut blockers, unverifiable): (Vec<crate::deletion::Blocker>, HashSet<String>),
    ) -> Result<()> {
        blockers.extend(data.deletion_blockers(target)?);
        for run in runs.iter().filter(|r| !unverifiable.contains(&r.id)) {
            if let Err(error) = self.validate_recorded_endpoint(data, run) {
                blockers.push(crate::deletion::Blocker::run(run, error));
            }
        }
        if data.deletion_runs(target)? != runs {
            blockers.push(data.deletion_blocker(
                target,
                "Descendants changed during deletion checks; refresh and review again",
            ));
        }
        crate::deletion::reject_blockers(blockers)
    }
    async fn preview_deletion(
        &self,
        target: &crate::deletion::Target,
    ) -> Result<crate::deletion::Preview> {
        let _guard = self.interactions.lock().await;
        let runs = self.store.lock().unwrap().data.deletion_runs(target)?;
        let blockers = self.deletion_absence_blockers(&runs).await;
        let store = self.store.lock().unwrap();
        self.validate_deletion_records(&store.data, target, &runs, blockers)?;
        store.data.deletion_preview(target)
    }
    async fn delete_records(
        &self,
        expected: &crate::deletion::Preview,
        confirmation: &str,
    ) -> Result<()> {
        let _guard = self.interactions.lock().await;
        anyhow::ensure!(
            confirmation == expected.confirmation,
            "Type the current slug or run name exactly to confirm deletion"
        );
        let runs = self
            .store
            .lock()
            .unwrap()
            .data
            .deletion_runs(&expected.target)?;
        let blockers = self.deletion_absence_blockers(&runs).await;
        let mut store = self.store.lock().unwrap();
        self.validate_deletion_records(&store.data, &expected.target, &runs, blockers)?;
        store.delete_records(expected, confirmation, &runs)?;
        self.client_versions
            .lock()
            .unwrap()
            .retain_runs(&store.data.runs);
        Ok(())
    }
    fn deletion_error(&self, error: anyhow::Error, target: &crate::deletion::Target) -> Response {
        let blockers = if let Some(blocked) = error.downcast_ref::<crate::deletion::Blocked>() {
            blocked.0.clone()
        } else {
            vec![self
                .store
                .lock()
                .unwrap()
                .data
                .deletion_blocker(target, error.to_string())]
        };
        Response::DeletionBlocked {
            ok: false,
            error: error.to_string(),
            blockers,
        }
    }

    /// Re-verify against a fresh snapshot, then focus. A stale or reused pane
    /// never receives the action.
    async fn focus(&self, run_id: &str) -> Result<RunView> {
        let run = self.recorded_run(run_id)?;
        let panes = self
            .host_panes(&run.host)
            .await
            .map_err(|e| anyhow::anyhow!("Herdr unavailable: {}", e.message))?;
        let frame = crate::continuation::presence_frame(&run, &panes);
        let verification = verify(&run, &frame, &self.endpoint_for_run(&run)?.session());
        if !verification.focusable {
            anyhow::bail!("refused: {} ({})", verification.reason, run.id);
        }
        let pane = run.pane_id.as_deref().unwrap_or_default();
        self.herdr_for(&run.host)?
            .focus_pane(
                pane,
                crate::host::RequestIdentity {
                    id: "focus",
                    spoke: run.spoke_id.as_deref(),
                    session: &run.herdr_session,
                    target: run.herdr_target.as_ref(),
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!("Herdr could not focus the pane: {}", e.message))?;
        Ok(self.view(run, &Ok(panes)).await)
    }

    fn set(&self, id: &str, f: impl FnOnce(&mut Run)) {
        // A poisoned lock still guards consistent data: runs are updated whole.
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = store.update_run(id, f) {
            eprintln!("could not save run {id}: {e:#}");
        }
    }

    async fn finish_launch(&self, run: Run) {
        let id = run.id.clone();
        self.start_launch(run).await;
        self.submit_workflow_prompt(&id).await;
    }

    /// Resume a never-attempted task once at startup or after a confirmed start.
    /// Recovery requires a recorded native conversation; it cannot discover one
    /// by sending the task. Fresh pane verification still occurs before intent.
    fn resume_first_prompt(self: &Arc<Self>, id: &str) {
        let Ok(run) = self.recorded_run(id) else {
            return;
        };
        if run
            .continuations
            .iter()
            .any(|a| a.preview.action == crate::continuation::Action::Resume)
            || run.archived_ms.is_some()
            || run.exited_ms.is_some()
            || run.controls_unsettled()
            || run.status != RunStatus::Running
            || run
                .launch
                .as_ref()
                .is_none_or(|l| l.final_prompt.is_empty())
            || run.launch_prompt_outcome.is_some()
        {
            return;
        }
        if let Some(reason) = self.first_prompt_recovery_decline(&run) {
            self.set(id, |r| r.detail = format!("Workflow prompt was not sent: guarded recovery declined: {reason}. Start a new verified run for this task."));
            return;
        }
        if !self.resuming_prompts.lock().unwrap().insert(id.into()) {
            return;
        }
        let task = FirstPromptResume {
            hub: self.clone(),
            id: id.into(),
        };
        tokio::spawn(async move {
            task.hub.submit_workflow_prompt(&task.id).await;
        });
    }

    fn first_prompt_recovery_decline(&self, run: &Run) -> Option<String> {
        if run.agent_session.is_none() {
            return Some("no recorded agent conversation".into());
        }
        match self.endpoint_for_run(run) {
            Err(e) => Some(format!("{e:#}")),
            Ok(endpoint) if endpoint.session() != run.herdr_session => {
                Some("the recorded Herdr session is not configured".into())
            }
            Ok(_) => None,
        }
    }

    fn first_prompt_timeout_detail(&self, run: &Run) -> String {
        match self.first_prompt_recovery_decline(run) {
            None => FIRST_PROMPT_TIMEOUT.into(),
            Some(reason) => format!("Workflow prompt was not sent: readiness deadline elapsed; guarded recovery is unavailable: {reason}. Start a new verified run for this task."),
        }
    }

    async fn submit_workflow_prompt(&self, id: &str) {
        self.submit_workflow_prompt_before(id, tokio::time::Instant::now() + READY_TIMEOUT)
            .await;
    }

    async fn submit_workflow_prompt_before(&self, id: &str, deadline: tokio::time::Instant) {
        loop {
            let local = self
                .recorded_run(id)
                .is_ok_and(|run| run.host == LOCAL_HOST);
            let _guard = if local {
                Some(self.interactions.lock().await)
            } else {
                None
            };
            let Ok(run) = self.recorded_run(id) else {
                return;
            };
            let Some(settings) = &run.launch else {
                return;
            };
            if settings.final_prompt.is_empty() {
                return;
            }
            if run.archived_ms.is_some()
                || run.exited_ms.is_some()
                || run.controls_unsettled()
                || run.status != RunStatus::Running
                || run.launch_prompt_outcome.is_some()
            {
                return;
            }
            if let Err(error) =
                crate::workflow::validate_prompt_text(&settings.final_prompt, "stored task prompt")
            {
                self.set(id, |run| {
                    run.detail = format!("Workflow prompt was not sent: {error}")
                });
                return;
            }
            let endpoint = match self.endpoint_for_run(&run) {
                Ok(endpoint) => endpoint,
                Err(e) => {
                    self.set(id, |r| {
                        r.detail =
                            format!("Workflow prompt was not sent: endpoint unavailable: {e:#}")
                    });
                    return;
                }
            };
            if let Ok(panes) = self.host_panes(&run.host).await {
                if !verify(&run, &panes, &endpoint.session())
                    .controls
                    .is_empty()
                {
                    if let Some(pane) = panes
                        .iter()
                        .find(|p| Some(&p.pane_id) == run.pane_id.as_ref())
                    {
                        if matches!(pane.agent_status.as_deref(), Some("idle" | "done")) {
                            let timeout_detail = self.first_prompt_timeout_detail(&run);
                            let intent = {
                                let mut store = self.store.lock().unwrap();
                                // Lock contention and a successful remote probe
                                // can both finish after readiness expired. Check
                                // at the final durable input-intent boundary.
                                if tokio::time::Instant::now() >= deadline {
                                    if let Err(e) = store.update_run(id, |r| {
                                        if r.launch_prompt_outcome.is_none() {
                                            r.detail = timeout_detail;
                                        }
                                    }) {
                                        eprintln!("could not save initial task timeout: {e:#}");
                                    }
                                    return;
                                }
                                store.begin_launch_prompt(id, pane.agent_session.clone())
                            };
                            match intent {
                                Ok(true) => {
                                    let success = endpoint
                                        .prompt_run(&run, &settings.final_prompt)
                                        .await
                                        .is_ok();
                                    self.set(id, |r| {
                                        if let Some(outcome) = &mut r.launch_prompt_outcome {
                                            outcome.submitted(success);
                                        }
                                    });
                                }
                                Ok(false) => {}
                                Err(e) => self.set(id, |r| {
                                    r.detail = format!("Workflow prompt was not sent: {e:#}")
                                }),
                            }
                            return;
                        }
                    }
                }
            }
            drop(_guard);
            if tokio::time::Instant::now() >= deadline {
                let detail = self.first_prompt_timeout_detail(&run);
                self.set(id, |r| {
                    if r.launch_prompt_outcome.is_none() {
                        r.detail = detail;
                    }
                });
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn start_launch(&self, run: Run) {
        let fail = |detail: String, no_herdr_launch_attempt| {
            self.set(&run.id, |r| {
                r.status = RunStatus::Failed;
                r.detail = detail;
                r.start_refused_before_input = false;
                r.no_herdr_launch_attempt = no_herdr_launch_attempt;
            })
        };
        let herdr = match self.endpoint_for_run(&run) {
            Ok(h) => h,
            Err(e) => return fail(format!("{e:#}"), true),
        };
        let remote = matches!(herdr, Herdr::Remote(_));
        let (workspace, grouping_note) = match self.workspace_placement(&run, &herdr).await {
            Placement::Workspace(id) => (id, String::new()),
            Placement::Refused(reason) => return fail(reason, true),
            Placement::Ungrouped(reason) => {
                let workspace = match herdr.panes().await {
                    Ok(p) => p.into_iter().find_map(|p| p.workspace_id),
                    Err(e) => return fail(format!("Herdr unavailable: {}", e.message), true),
                };
                let Some(workspace) = workspace else {
                    return fail(
                        "the Herdr session has no workspace to launch into".into(),
                        true,
                    );
                };
                (
                    workspace,
                    format!(" (workspace grouping skipped: {reason})"),
                )
            }
        };
        let (mut agent_args, mut env) = if remote {
            match herdr.prepare_run(&run).await {
                Ok(args) => (args, Vec::new()),
                Err(e) => {
                    return fail(
                        format!("could not prepare execution-host MCP: {}", e.message),
                        true,
                    )
                }
            }
        } else {
            match crate::mcp::launch_setup_for_run(
                &self.mcp.dir,
                &self.mcp.exe,
                &self.mcp.socket,
                &run,
            ) {
                Ok(setup) => setup,
                Err(e) => return fail(format!("could not prepare MCP configuration: {e:#}"), true),
            }
        };
        if let Some(settings) = &run.launch {
            if let Some(model) = &settings.model {
                if run.cli == "opencode" {
                    // This TUI has no --model flag. Its per-tab config supplies the default.
                    for entry in &mut env {
                        if let Some(raw) = entry.strip_prefix("OPENCODE_CONFIG_CONTENT=") {
                            let mut config: serde_json::Value =
                                serde_json::from_str(raw).expect("our generated MCP config");
                            config["model"] = serde_json::json!(model);
                            *entry = format!("OPENCODE_CONFIG_CONTENT={config}");
                        }
                    }
                } else {
                    agent_args.extend(["--model".into(), model.clone()]);
                }
            }
        }
        // Nothing reaches Herdr for a command its terminal would refuse.
        let line = crate::herdr::launch_line_len(&run.cli, &agent_args);
        if line > crate::herdr::LAUNCH_LINE_BUDGET {
            // A protocol 5 spoke returns the Claude guidance inline, which no
            // shorter path or model name can fix; only upgrading the spoke can.
            // The hub did not observe that, only the older protocol, so the
            // message says "most likely" and keeps the shorten advice as a fallback.
            let older_spoke = if remote && run.cli == "claude" {
                herdr
                    .spoke_protocol()
                    .filter(|protocol| *protocol < u64::from(crate::spoke::PROTOCOL))
            } else {
                None
            };
            let detail = match older_spoke {
                Some(protocol) => format!(
                    "the {} launch command is about {line} bytes, over the {}-byte limit for a terminal line; nothing was sent to Herdr. The spoke on host {} speaks protocol {protocol}, older than this hub's protocol {}, and a spoke older than this hub returns the agent guidance inline, which most likely explains it. Upgrade Drover on that host and restart its spoke (python3 tools/upgrade-spoke.py user@host path/to/drover; see docs/spoke.md, Upgrade a host); shorten the Drover state directory path or the model name if that does not help",
                    cli_label(&run.cli),
                    crate::herdr::LAUNCH_LINE_BUDGET,
                    run.host,
                    crate::spoke::PROTOCOL
                ),
                None => format!(
                    "the {} launch command is about {line} bytes, over the {}-byte limit for a terminal line; nothing was sent to Herdr. Shorten the Drover state directory path or the model name",
                    cli_label(&run.cli),
                    crate::herdr::LAUNCH_LINE_BUDGET
                ),
            };
            return fail(detail, true);
        }
        let label = continuation_label(&run);
        // Recorded before the request: the name can change before an
        // unconfirmed create is looked up, and the lookup must use this label.
        // A label that cannot be saved refuses the launch, as after a lost
        // reply and a hub restart the tab would be looked up under another label.
        let is_resume = resume_request(&run).is_some();
        let recorded = {
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            let before = store
                .data
                .runs
                .iter()
                .find(|r| r.id == run.id)
                .map(|r| (r.tab_label.clone(), r.resume_tab_label.clone()));
            let saved = store.update_run(&run.id, |r| {
                if is_resume {
                    r.resume_tab_label = Some(label.clone());
                } else {
                    r.tab_label = Some(label.clone());
                }
            });
            if saved.is_err() {
                // update_run keeps its change in memory; the refused run must
                // not keep a label that was never recorded.
                if let (Some((tab, resume)), Some(r)) =
                    (before, store.data.runs.iter_mut().find(|r| r.id == run.id))
                {
                    r.tab_label = tab;
                    r.resume_tab_label = resume;
                }
            }
            saved
        };
        if let Err(e) = recorded {
            return fail(
                format!("the run state could not be saved ({e:#}); nothing was sent to Herdr"),
                // A resume continues a run whose first agent did run.
                !is_resume,
            );
        }
        let tab = match herdr
            .create_tab(
                crate::host::RequestIdentity {
                    id: &format!("{}:tab", run.id),
                    spoke: run.spoke_id.as_deref(),
                    session: &run.herdr_session,
                    target: run.herdr_target.as_ref(),
                },
                &workspace,
                &run.cwd,
                &label,
                &env,
            )
            .await
        {
            Ok(t) => t,
            // A malformed or interrupted reply can follow successful creation.
            Err(e)
                if matches!(
                    e.kind.as_str(),
                    "timeout" | "link_lost" | "ambiguous" | "bad_output" | "signal"
                ) =>
            {
                // The tab may exist. Look it up by label so the owner can find it.
                let found = herdr.find_tab_pane(&label).await.ok().flatten();
                return self.set(&run.id, |r| {
                    r.status = RunStatus::Unknown;
                    r.detail = format!("Launch outcome unknown: {}", e.message);
                    if let Some(t) = found {
                        r.pane_id = Some(t.pane_id);
                        r.terminal_id = t.terminal_id;
                    }
                });
            }
            Err(e) => return fail(e.message, false),
        };
        self.set(&run.id, |r| {
            r.pane_id = Some(tab.pane_id.clone());
            r.terminal_id = tab.terminal_id.clone();
            r.detail = format!("Starting {}{grouping_note}", cli_label(&run.cli));
        });
        let resume = run
            .continuations
            .last()
            .filter(|a| a.preview.action == crate::continuation::Action::Resume);
        let started = if let Some(attempt) = resume {
            let native = match &attempt.preview.native_session {
                Some(native) => native,
                None => return fail("Missing native resume witness".into(), false),
            };
            herdr
                .resume_native(
                    crate::host::RequestIdentity {
                        id: &format!("{}:resume:{}", run.id, attempt.request_id),
                        spoke: run.spoke_id.as_deref(),
                        session: &run.herdr_session,
                        target: run.herdr_target.as_ref(),
                    },
                    &tab,
                    native,
                    run.agent_session.as_deref().unwrap_or_default(),
                    &agent_args,
                )
                .await
        } else {
            herdr
                .start_agent(
                    crate::host::RequestIdentity {
                        id: &format!("{}:start", run.id),
                        spoke: run.spoke_id.as_deref(),
                        session: &run.herdr_session,
                        target: run.herdr_target.as_ref(),
                    },
                    &run.id,
                    &run.cli,
                    &tab.pane_id,
                    &agent_args,
                    READY_TIMEOUT,
                )
                .await
        };
        if resume.is_some() {
            match started {
                Ok(()) => {
                    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
                    while tokio::time::Instant::now() < deadline {
                        match self.confirm_resume_binding(&run.id).await {Ok(true)=>return,Ok(false)=>{},Err(error)=>return self.set(&run.id,|r|{r.status=RunStatus::Unknown;r.detail=format!("Resume identity remains unknown: {error:#}. Nothing will be repeated");})};
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    self.set(&run.id,|r|{r.status=RunStatus::Unknown;r.detail="Resume outcome unknown: no current process-bound original UUID. Inspect the provisional pane; nothing will be repeated".into();});
                }
                Err(error) if error.kind == "resume_refused" => return fail(error.message, false),
                Err(error) if error.kind == "line_limit" => {
                    return self.set(&run.id, |r| {
                        record_line_limit_refusal(r, true, &error.message)
                    })
                }
                Err(error) => self.set(&run.id, |r| {
                    r.status = RunStatus::Unknown;
                    r.detail = format!(
                        "Resume admission outcome unknown: {}. Nothing will be repeated",
                        error.message
                    );
                }),
            }
            return;
        }
        match started {
            Ok(()) => {
                let identity = herdr
                    .panes()
                    .await
                    .ok()
                    .and_then(|panes| {
                        panes.into_iter().find(|p| {
                            p.pane_id == tab.pane_id
                                && p.terminal_id == tab.terminal_id
                                && p.agent.as_deref() == Some(run.cli.as_str())
                        })
                    })
                    .and_then(|p| p.agent_session);
                if run
                    .continuations
                    .last()
                    .is_some_and(|a| a.preview.action == crate::continuation::Action::Resume)
                    && (identity.is_none() || identity != run.agent_session)
                {
                    return self.set(&run.id, |r| { r.status = RunStatus::Unknown; r.detail = "Resume outcome unknown: original native session was not observed; nothing will be resent".into(); });
                }
                self.set(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.detail = format!("{} is ready{grouping_note}", cli_label(&run.cli));
                    if !r.pin_session(identity) {
                        r.status = RunStatus::Unknown;
                        r.detail = "Agent conversation changed during launch".into();
                    }
                });
            }
            Err(e) => {
                if e.kind == "line_limit" {
                    return self.set(&run.id, |r| record_line_limit_refusal(r, false, &e.message));
                }
                if e.kind == "agent_pane_busy" {
                    return self.set(&run.id, |r| {
                        r.status = RunStatus::Failed;
                        r.detail = format!("Agent was not started: {}", e.message);
                    });
                }
                // A CLI dialog the owner must answer in the pane is not a failure.
                let screen = herdr.read_agent(&tab.pane_id).await;
                if run.cli == "claude" && screen.is_ok_and(|s| is_trust_dialog(&s)) {
                    return self.await_trust(&herdr, &run, &tab.pane_id).await;
                }
                // An unsupported native prompt still belongs to a live CLI, but
                // only the pane may answer it in this terminal launch mode.
                let blocked = herdr.panes().await.ok().and_then(|panes| {
                    panes.into_iter().find(|p| {
                        p.pane_id == tab.pane_id
                            && p.terminal_id == tab.terminal_id
                            && p.agent.as_deref() == Some(run.cli.as_str())
                            && p.agent_status.as_deref() == Some("blocked")
                    })
                });
                if let Some(live) = blocked {
                    if run
                        .continuations
                        .last()
                        .is_some_and(|a| a.preview.action == crate::continuation::Action::Resume)
                        && (live.agent_session.is_none() || live.agent_session != run.agent_session)
                    {
                        return self.set(&run.id, |r| { r.status = RunStatus::Unknown; r.detail = "Resume outcome unknown: blocked CLI did not prove the same native session".into(); });
                    }
                    return self.set(&run.id, |r| {
                        r.status = RunStatus::Running;
                        if !r.pin_session(live.agent_session) {
                            r.status = RunStatus::Unknown;
                            r.detail = "Agent conversation changed during startup".into();
                            return;
                        }
                        r.detail = format!(
                            "{} is waiting on a native request; open the pane to finish startup",
                            cli_label(&run.cli)
                        );
                    });
                }
                // Herdr may have started the agent before reporting the error.
                self.set(&run.id, |r| {
                    r.status = RunStatus::Unknown;
                    r.detail = format!("Launch outcome unknown: {}", e.message);
                })
            }
        }
    }

    /// Hold the launch open while Claude Code asks to trust the folder. The
    /// owner answers in the pane (**Open pane**); Drover sees the dialog go.
    async fn await_trust(&self, herdr: &Herdr, run: &Run, pane: &str) {
        self.set(&run.id, |r| {
            r.awaiting_owner = Some("trust_folder".into());
            r.attention_since_ms = Some(crate::state::now_ms());
            r.detail = format!(
                "Waiting for owner: Claude Code asks whether to trust {}. Open the pane to answer.",
                r.cwd
            );
        });
        let deadline = tokio::time::Instant::now() + TRUST_WAIT;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(TRUST_POLL).await;
            if self.endpoint_for_run(run).is_err() || herdr.session() != run.herdr_session {
                return self.set(&run.id, |r| {
                    r.status = RunStatus::Unknown;
                    r.awaiting_owner = None;
                    r.detail =
                        "Launch outcome unknown: the execution host identity changed while waiting"
                            .into();
                });
            }
            match herdr.read_agent(pane).await {
                Ok(s) if is_trust_dialog(&s) => {}
                // The dialog is gone: the owner answered. Claude Code may still be
                // starting, so wait until Herdr reports it. A refusal exits the
                // CLI, which the read error below catches.
                Ok(_) => {
                    let recorded = self.recorded_run(&run.id).ok();
                    let live = herdr.panes().await.ok().and_then(|panes| {
                        panes.into_iter().find(|p| {
                            p.pane_id == pane
                                && p.agent.as_deref() == Some("claude")
                                && recorded
                                    .as_ref()
                                    .is_some_and(|r| r.terminal_id == p.terminal_id)
                        })
                    });
                    if let Some(live) = live {
                        if run.continuations.last().is_some_and(|a| {
                            a.preview.action == crate::continuation::Action::Resume
                        }) && (live.agent_session.is_none()
                            || live.agent_session != run.agent_session)
                        {
                            return self.set(&run.id,|r|{r.status=RunStatus::Unknown;r.detail="Resume outcome unknown: original native session was not observed after trust".into();r.awaiting_owner=None;});
                        }
                        return self.set(&run.id, |r| {
                            r.awaiting_owner = None;
                            r.status = RunStatus::Running;
                            r.detail = "Claude Code is ready".into();
                            if !r.pin_session(live.agent_session) {
                                r.status = RunStatus::Unknown;
                                r.detail = "Agent conversation changed during startup".into();
                            }
                            if let Some(decision) = &mut r.trust_decision {
                                decision
                                    .outcome
                                    .observed(decision.allow && r.status == RunStatus::Running);
                            }
                        });
                    }
                }
                // The CLI left the pane (the owner declined, or closed it): stop waiting.
                Err(_) => {
                    let left = matches!(herdr.panes().await, Ok(p)
                        if !p.iter().any(|p| p.pane_id == pane && p.agent.as_deref() == Some("claude")));
                    if left {
                        return self.set(&run.id, |r| {
                            r.awaiting_owner = None;
                            r.status = RunStatus::Unknown;
                            r.detail = "Launch outcome unknown: Claude Code left the pane while waiting on the trust dialog (declined or closed)".into();
                            if let Some(decision)=&mut r.trust_decision { decision.outcome.observed(!decision.allow); }

                        });
                    }
                }
            }
        }
        self.set(&run.id, |r| {
            r.awaiting_owner = None;
            r.status = RunStatus::Unknown;
            r.detail = "Launch outcome unknown: Claude Code did not become ready after the trust dialog in time".into();
        });
    }

    /// The question, only if it belongs to `run_id`.
    fn scoped_question(&self, run_id: &str, question_id: &str) -> Result<Question> {
        let store = self.store.lock().unwrap();
        let run = store
            .data
            .runs
            .iter()
            .find(|r| r.id == run_id)
            .context("unknown run")?;
        anyhow::ensure!(run.exited_ms.is_none() && !run.control_actions.iter().any(|a| a.action==crate::run_controls::Action::Exit && a.unsettled()), "Agent exited or exit remains uncertain; saved answers wait for explicit verified resume or owner reconciliation");
        match store.question(question_id) {
            Some(q) if q.run_id == run_id => Ok(q.clone()),
            _ => anyhow::bail!("run {run_id} has no question {question_id}"),
        }
    }

    /// Wait for the owner's answer, up to `wait`. Returns the question as it
    /// stands when the answer arrives or time runs out.
    async fn wait_answer(
        &self,
        run_id: &str,
        question_id: &str,
        wait: Duration,
    ) -> Result<Question> {
        *self
            .active_waits
            .lock()
            .unwrap()
            .entry(question_id.into())
            .or_default() += 1;
        let _waiting = AnswerWait {
            active: &self.active_waits,
            id: question_id.into(),
        };
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            // Register before checking so an answer saved in between is not missed.
            let notified = self.answered.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let q = self.scoped_question(run_id, question_id)?;
            if q.status != QuestionStatus::Waiting {
                return Ok(q);
            }
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(deadline) => return Ok(q),
            }
        }
    }

    async fn dispatch(
        self: &Arc<Self>,
        req: Request,
        authenticated_settings: Option<crate::workflow::EffectiveLaunch>,
    ) -> Response {
        let err = |e: anyhow::Error| Response::Err {
            ok: false,
            error: e.to_string(),
        };
        let reporting_run = match &req {
            Request::ReportStatus { run_id, .. }
            | Request::AskQuestion { run_id, .. }
            | Request::AskQuestionBatch { run_id, .. }
            | Request::GetQuestionBatch { run_id, .. }
            | Request::WaitAnswer { run_id, .. }
            | Request::AckDelivery { run_id, .. }
            | Request::ReportArtifact { run_id, .. }
            | Request::ReportPush { run_id, .. } => Some(run_id),
            _ => None,
        };
        if let Some(id) = reporting_run {
            if self.recorded_run(id).is_ok_and(|r| {
                r.continuations
                    .last()
                    .is_some_and(|a| a.preview.action == crate::continuation::Action::Resume)
                    && r.exited_ms.is_none()
                    && r.status != RunStatus::Running
            }) {
                return err(anyhow::anyhow!("Native resume identity is not yet verified; prior questions and reports remain private"));
            }
        }
        match req {
            Request::ConfirmAuthentication { .. }
            | Request::AuthenticationConfirmationStatus { .. } => err(anyhow::anyhow!(
                "Authentication confirmation cannot be nested"
            )),
            Request::AuthenticationStatus { host_id, force } => {
                match self.authentication_status(&host_id, force).await {
                    Ok(authentication) => Response::AuthenticationStatus {
                        ok: true,
                        authentication,
                    },
                    Err(e) => err(e),
                }
            }
            Request::Diagnostics { host_id } => match self
                .diagnostics_with_timeout(&host_id, Duration::from_secs(30))
                .await
            {
                Ok(diagnostics) => Response::Diagnostics {
                    ok: true,
                    diagnostics,
                },
                Err(error) => err(error),
            },
            Request::Continuations { run_id } => {
                let observed = self.recorded_run(&run_id);
                match observed {
                    Ok(run) => {
                        let panes = self.host_panes(&run.host).await;
                        let run = match self.record_run_observation(&run, &panes) {
                            Ok(run) => run,
                            Err(e) => return err(e),
                        };
                        let absence = self
                            .verify_archive_absence(&run)
                            .await
                            .err()
                            .map(|e| format!("{e:#}"));
                        let store = self.store.lock().unwrap();
                        let mut continuation = crate::continuation::view(&store.data, &run);
                        if let Some(error) = absence {
                            for (label, capability) in [
                                ("Resume", &mut continuation.resume),
                                ("Launch again", &mut continuation.launch_again),
                            ] {
                                if capability.enabled {
                                    capability.enabled = false;
                                    capability.reason = format!("{label} unavailable: {error}");
                                }
                            }
                        }
                        Response::Continuations {
                            ok: true,
                            continuation,
                        }
                    }
                    Err(e) => err(e),
                }
            }
            Request::PreviewContinuation { run_id, action } => {
                match self.continuation_preview(&run_id, action).await {
                    Ok(continuation_preview) => Response::ContinuationPreview {
                        ok: true,
                        continuation_preview,
                    },
                    Err(e) => err(e),
                }
            }
            Request::ContinueRun {
                request_id,
                expected,
            } => match self.continue_run(&request_id, &expected).await {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::ContinuationStatus { request_id } => {
                match self.continuation_status(&request_id).await {
                    Ok(run) => Response::WorkflowLaunchStatus { ok: true, run },
                    Err(e) => err(e),
                }
            }
            Request::Planning => Response::Planning {
                ok: true,
                planning: self.store.lock().unwrap().data.planning.clone(),
            },
            Request::SetDefaultWorkstream {
                project_id,
                workstream_id,
            } => {
                let result = self.store.lock().unwrap().planning_edit(|d| {
                    crate::planning::check_workstream(d, &project_id, &workstream_id)?;
                    d.planning
                        .project_workstreams
                        .insert(project_id, workstream_id);
                    Ok(())
                });
                match result {
                    Ok(()) => Response::Done { ok: true },
                    Err(e) => err(e),
                }
            }
            Request::RegisterMap {
                map_id,
                project_id,
                host,
                path,
                workstream_id,
            } => match self
                .register_map(map_id, &project_id, &host, &path, workstream_id.as_deref())
                .await
            {
                Ok(map) => Response::Map { ok: true, map },
                Err(e) => err(e),
            },
            Request::ReleaseRetiredTicket {
                map_id,
                ticket,
                registration_revision,
            } => {
                let result = self.store.lock().unwrap().release_retired_ticket(
                    &map_id,
                    ticket,
                    registration_revision,
                );
                match result {
                    Ok(released) => match self.refresh_map(&map_id).await {
                        Ok(map) => Response::Map { ok: true, map },
                        // The number is already free and saved. A refused or
                        // failed refresh must not report the release as failed
                        // (a retry would say "not retired"); the next sweep
                        // re-reads the map.
                        Err(_) => Response::Map {
                            ok: true,
                            map: self
                                .store
                                .lock()
                                .unwrap()
                                .data
                                .planning
                                .maps
                                .iter()
                                .find(|m| m.id == map_id)
                                .cloned()
                                .unwrap_or(released),
                        },
                    },
                    Err(e) => err(e),
                }
            }
            Request::RefreshMap { map_id } => match self.refresh_map(&map_id).await {
                Ok(map) => Response::Map { ok: true, map },
                Err(e) => err(e),
            },
            Request::PreviewMapLifecycle { map_id, action } => {
                let preview = self
                    .store
                    .lock()
                    .unwrap()
                    .data
                    .map_lifecycle_preview(&map_id, action);
                match preview {
                    Ok(lifecycle_preview) => Response::MapLifecyclePreview {
                        ok: true,
                        lifecycle_preview,
                    },
                    Err(e) => err(e),
                }
            }
            Request::ApplyMapLifecycle {
                map_id,
                action,
                registration_revision,
            } => match self
                .apply_map_lifecycle(&map_id, action, registration_revision)
                .await
            {
                Ok(Some(map)) => Response::Map { ok: true, map },
                Ok(None) => Response::Done { ok: true },
                Err(e) => err(e),
            },
            Request::PrepareMapDecision {
                map_id,
                ticket,
                authority,
                revision,
                request_id,
                answer,
            } => {
                match self
                    .prepare_map_decision(
                        &map_id,
                        ticket,
                        authority,
                        revision,
                        &request_id,
                        &answer,
                    )
                    .await
                {
                    Ok(decision) => Response::DecisionStatus { ok: true, decision },
                    Err(error) => err(error),
                }
            }
            Request::MapDecisionStatus {
                map_id,
                ticket,
                request_id,
            } => match self.map_decision_status(&map_id, ticket, &request_id).await {
                Ok(decision) => Response::DecisionStatus { ok: true, decision },
                Err(error) => err(error),
            },
            Request::ResolveMapDecision {
                map_id,
                ticket,
                authority,
                revision,
                request_id,
                answer,
            } => match self
                .resolve_map_decision(&map_id, ticket, authority, revision, request_id, answer)
                .await
            {
                Ok(map) => Response::MapDecision {
                    ok: true,
                    map: Some(map),
                    outcome: crate::planning::DecisionOutcome::Committed,
                },
                Err(e) => Response::MapDecision {
                    ok: true,
                    map: None,
                    outcome: if e.is::<crate::planning::DecisionRefused>() {
                        crate::planning::DecisionOutcome::Refused {
                            error: e.to_string(),
                        }
                    } else {
                        crate::planning::DecisionOutcome::Uncertain {
                            error: e.to_string(),
                        }
                    },
                },
            },
            Request::Wayfinder { .. } => err(anyhow::anyhow!(
                "Wayfinder must pass the shared source authentication admission"
            )),
            Request::PreviewSource { request, options } => {
                match self.source_preview(&request, &options).await {
                    Ok(source_preview) => Response::SourcePreview {
                        ok: true,
                        source_preview,
                    },
                    Err(e) => err(e),
                }
            }
            Request::PreviewSourceBatch {
                map_id,
                tickets,
                options,
            } => match self.source_batch_preview(&map_id, tickets, options).await {
                Ok(batch_preview) => Response::SourceBatchPreview {
                    ok: true,
                    batch_preview,
                },
                Err(e) => err(e),
            },
            Request::RederiveBatchRow {
                expected,
                ticket_digest,
            } => match self.rederive_batch_row(&expected, &ticket_digest).await {
                Ok(source_preview) => Response::SourcePreview {
                    ok: true,
                    source_preview,
                },
                Err(e) => err(e),
            },
            Request::LaunchSource {
                request_id,
                expected,
            } => match self.launch_source(&request_id, &expected).await {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::SourceLaunchStatus { request_id } => Response::WorkflowLaunchStatus {
                ok: true,
                run: self
                    .store
                    .lock()
                    .unwrap()
                    .source_request(&request_id)
                    .cloned(),
            },
            Request::Artifacts => self.artifact_response(),
            Request::AttachArtifact {
                scope,
                reference,
                artifact_id,
                group,
                title,
            } => {
                let prepared = match reference {
                    Some(reference) => match self.prepare_artifact(reference, group).await {
                        Ok(prepared) => Some(prepared),
                        Err(e) => return err(e),
                    },
                    None => None,
                };
                match self.store.lock().unwrap().attach_prepared_artifact(
                    scope,
                    artifact_id,
                    &title,
                    prepared,
                ) {
                    Ok(artifact) => Response::Artifact { ok: true, artifact },
                    Err(e) => err(e),
                }
            }
            Request::PreviewArtifactMap {
                artifact_id,
                project_id,
            } => match self.artifact_map_location(&artifact_id, &project_id).await {
                Ok((host, checkout, path)) => Response::ArtifactMapPreview {
                    ok: true,
                    project_id,
                    host,
                    checkout,
                    path,
                },
                Err(e) => err(e),
            },
            Request::SetArtifactType {
                artifact_id,
                owner_override,
            } => match self
                .store
                .lock()
                .unwrap()
                .set_artifact_type(&artifact_id, owner_override)
            {
                Ok(artifact) => Response::Artifact { ok: true, artifact },
                Err(e) => err(e),
            },
            Request::RegisterArtifactMap {
                artifact_id,
                project_id,
                checkout,
                path,
            } => match self
                .register_artifact_map(&artifact_id, &project_id, &checkout, &path)
                .await
            {
                Ok(map) => Response::Map { ok: true, map },
                Err(e) => err(e),
            },
            Request::OpenMarkview {
                artifact_id,
                review,
            } => match self.open_markview(&artifact_id, review).await {
                Ok((session, reused)) => Response::MarkviewSession {
                    ok: true,
                    url: session.url(),
                    session: session.public(),
                    reused,
                },
                Err(e) => err(anyhow::anyhow!("{e:#}")),
            },
            Request::StopMarkview { session_id } => match self.stop_markview(&session_id).await {
                Ok(()) => Response::Done { ok: true },
                Err(e) => err(anyhow::anyhow!("{e:#}")),
            },
            Request::DetachArtifact {
                attachment_id,
                expected_revision,
            } => {
                match self
                    .store
                    .lock()
                    .unwrap()
                    .detach_artifact(&attachment_id, expected_revision)
                {
                    Ok(()) => Response::Done { ok: true },
                    Err(e) => err(e),
                }
            }
            Request::ReportPush {
                run_id,
                report_id,
                repository,
                reference,
                sha,
            } => match self.store.lock().unwrap().report_push(
                &run_id,
                &report_id,
                &repository,
                &reference,
                sha.as_deref(),
            ) {
                Ok(push_report) => Response::PushReport {
                    ok: true,
                    push_report,
                },
                Err(e) => err(e),
            },
            Request::ReportArtifact {
                run_id,
                report_id,
                reference,
                group,
                title,
                handoff,
                declared_type,
                type_detection: _,
            } => {
                if matches!(
                    &reference,
                    crate::artifacts::ArtifactReference::ExecutionFile { .. }
                ) {
                    return err(anyhow::anyhow!(
                        "local agent reports cannot supply execution-host file observations"
                    ));
                }
                let detection = match &reference {
                    crate::artifacts::ArtifactReference::File { host, .. } if host == "local" => {
                        None
                    }
                    crate::artifacts::ArtifactReference::File { host, path } => {
                        let result = match self.source_binding(host, String::new(), path.clone()) {
                            Ok(source) => self
                                .source_call(
                                    &source,
                                    crate::planning::SourceOperation::InspectArtifact {
                                        path: path.clone(),
                                    },
                                )
                                .await
                                .ok()
                                .and_then(|r| r.artifact_detection),
                            Err(_) => None,
                        };
                        result.map(|mut d| {d.host=host.clone(); if d.path!=*path {d.verified=false;d.reason="Source identity differs from the reported path; verification unavailable".into();} d})
                    }
                    crate::artifacts::ArtifactReference::ExecutionFile { .. } => None,
                    _ => None,
                };
                let prepared = match self.prepare_artifact(reference, group).await {
                    Ok(prepared) => prepared,
                    Err(e) => return err(e),
                };
                match self.store.lock().unwrap().report_prepared_artifact(
                    &run_id,
                    &report_id,
                    &title,
                    handoff,
                    prepared.with_types(declared_type, detection),
                ) {
                    Ok(artifact) => Response::Artifact { ok: true, artifact },
                    Err(e) => err(e),
                }
            }
            Request::AckAttention { item_id, version } => {
                match self.store.lock().unwrap().ack_attention(&item_id, version) {
                    Ok(()) => Response::Done { ok: true },
                    Err(e) => err(e),
                }
            }
            Request::AcknowledgeArtifact { attention_id } => match self
                .store
                .lock()
                .unwrap()
                .acknowledge_artifact(&attention_id)
            {
                Ok(()) => Response::Done { ok: true },
                Err(e) => err(e),
            },
            Request::WatchRepository {
                project_id,
                repository,
                owner_login,
                enabled,
            } => {
                let added = self.store.lock().unwrap().watch_repository(
                    &project_id,
                    &repository,
                    &owner_login,
                    enabled,
                );
                match added {
                    Ok(()) => {
                        if enabled {
                            if let Ok(repo) = crate::artifacts::repository(&repository) {
                                // Reply now; the check lands on the card when it finishes.
                                let hub = self.clone();
                                tokio::spawn(async move {
                                    hub.check_added_watch(&project_id, &repo).await;
                                });
                            }
                        }
                        Response::Done { ok: true }
                    }
                    Err(e) => err(e),
                }
            }
            Request::RefreshGitHub => {
                if !self.github_press_allowed() {
                    return self.artifact_response();
                }
                match self.refresh_github().await {
                    Ok(()) => self.artifact_response(),
                    Err(e) => err(e),
                }
            }
            Request::WorkstreamHistory {
                workstream_id,
                cursor,
                report_day,
            } => {
                let source = {
                    let store = self.store.lock().unwrap();
                    store
                        .data
                        .workstreams
                        .iter()
                        .find(|w| w.id == workstream_id)
                        .map(|w| {
                            (
                                store.ledger_path(),
                                store.history_deletions(),
                                w.project_id.clone(),
                            )
                        })
                };
                match source {
                    Some((path, deleted, project_id)) => {
                        let source = crate::history::Source {
                            path,
                            deleted,
                            project_id,
                            workstream_id,
                        };
                        let mut reader = self.history_reader.clone().lock_owned().await;
                        match tokio::task::spawn_blocking(move || {
                            reader.page(source, cursor.as_deref(), report_day)
                        })
                        .await
                        {
                            Ok(history) => Response::WorkstreamHistory { ok: true, history },
                            Err(_) => err(anyhow::anyhow!("history worker unavailable")),
                        }
                    }
                    None => err(anyhow::anyhow!("unknown workstream {workstream_id}")),
                }
            }
            Request::Ledger { workstream_id } => match self.store.lock().unwrap().ledger_read() {
                Ok(mut ledger) => {
                    ledger.events.retain(|e| {
                        workstream_id
                            .as_ref()
                            .is_none_or(|id| e.workstream_id.as_ref() == Some(id))
                    });
                    Response::Ledger {
                        ok: true,
                        events: ledger.events,
                        skipped_records: ledger.skipped_records,
                    }
                }
                Err(e) => err(e),
            },
            Request::DeleteLedgerEvent { event_id } => {
                match self.store.lock().unwrap().delete_ledger_event(&event_id) {
                    Ok(()) => Response::LedgerDeleted { ok: true },
                    Err(e) => err(e),
                }
            }
            Request::Overview => {
                let s = self.store.lock().unwrap();
                let no_snapshot = Ok(Vec::new());
                let stale_runs = s
                    .data
                    .runs
                    .iter()
                    .filter_map(|r| Some((r.id.clone(), self.stale_notice(r, &no_snapshot)?)))
                    .collect();
                Response::Overview {
                    stale_runs,
                    unverified_archives: s.data.unverified_archives.clone(),
                    ok: true,
                    ledger_error: s.storage_warning(),
                    herdr_session: self.herdr.session.clone(),
                    projects: s.ranked_projects(),
                    workstreams: s.ranked_workstreams(),
                    workflows: s.data.workflows.clone(),
                    unknown_workstreams: s
                        .unknown_workstreams()
                        .into_iter()
                        .map(|(id, runs)| UnknownWorkstream {
                            label: format!("unknown workstream {id}"),
                            id,
                            runs,
                            read_only: true,
                        })
                        .collect(),
                    queue_acks: s.data.queue_acks.clone(),
                }
            }
            Request::ConfigureProject {
                project_id,
                default_host,
                checkouts,
            } => match self.store.lock().unwrap().configure_project(
                &project_id,
                default_host,
                checkouts,
            ) {
                Ok(project) => Response::Project { ok: true, project },
                Err(e) => err(e),
            },
            Request::SaveWorkflow {
                project_id,
                workflow_id,
                fields,
            } => match self.store.lock().unwrap().save_workflow(
                &project_id,
                workflow_id.as_deref(),
                fields,
            ) {
                Ok(workflow) => Response::Workflow { ok: true, workflow },
                Err(e) => err(e),
            },
            Request::PreviewWorkflow {
                workstream_id,
                options,
            } => {
                let preview = {
                    let store = self.store.lock().unwrap();
                    crate::workflow::resolve_settings(&store.data, &workstream_id, &options)
                };
                match preview {
                    Ok(preview) => match self.verify_workflow_host(&preview).await {
                        Ok(()) => Response::Preview { ok: true, preview },
                        Err(e) => err(e),
                    },
                    Err(e) => err(e),
                }
            }
            Request::WorkflowLaunchStatus { request_id } => Response::WorkflowLaunchStatus {
                ok: true,
                run: self
                    .store
                    .lock()
                    .unwrap()
                    .workflow_request(&request_id)
                    .cloned(),
            },
            Request::LaunchWorkflow {
                request_id,
                workstream_id,
                options,
                expected,
            } => {
                if let Some(run) = self
                    .store
                    .lock()
                    .unwrap()
                    .workflow_request(&request_id)
                    .cloned()
                {
                    return if run.workstream_id == workstream_id
                        && run.launch.as_ref() == Some(expected.as_ref())
                        && options.agrees_with(&expected)
                    {
                        Response::Run { ok: true, run }
                    } else {
                        err(anyhow::anyhow!(
                            "confirmation ID already belongs to different launch settings"
                        ))
                    };
                }
                let settings = crate::workflow::resolve_settings(
                    &self.store.lock().unwrap().data,
                    &workstream_id,
                    &options,
                );
                match settings {
                    Ok(settings) if settings == *expected => {
                        if let Err(e) = self.verify_workflow_host(&settings).await {
                            return err(e);
                        }
                        let cwd = settings.cwd.clone();
                        let cli = settings.cli.clone();
                        let host = settings.host.clone();
                        let agent_kind = settings.agent_kind;
                        match self
                            .launch_configured(
                                &workstream_id,
                                LaunchSelection {
                                    cwd: &cwd,
                                    cli: &cli,
                                    host: &host,
                                    agent_kind,
                                },
                                Some(settings),
                                Some((&request_id, &options)),
                            )
                            .await
                        {
                            Ok(run) => Response::Run { ok: true, run },
                            Err(e) => err(e),
                        }
                    }
                    Ok(_) => err(anyhow::anyhow!(
                        "launch settings changed; preview again before launching"
                    )),
                    Err(e) => err(e),
                }
            }
            Request::ResolveReference { reference } => {
                let store = self.store.lock().unwrap();
                if reference.contains('/') {
                    match store.resolve_workstream(&reference) {
                        Ok(w) => Response::Workstream {
                            ok: true,
                            workstream: w.clone(),
                        },
                        Err(e) => err(e),
                    }
                } else {
                    match store.resolve_project(&reference) {
                        Ok(p) => Response::Project {
                            ok: true,
                            project: p.clone(),
                        },
                        Err(e) => err(e),
                    }
                }
            }
            Request::EditProject {
                project_id,
                name,
                slug,
            } => match self
                .store
                .lock()
                .unwrap()
                .edit_project(&project_id, &name, &slug)
            {
                Ok(project) => Response::Project { ok: true, project },
                Err(e) => err(e),
            },
            Request::EditWorkstream {
                workstream_id,
                name,
                slug,
            } => match self
                .store
                .lock()
                .unwrap()
                .edit_workstream(&workstream_id, &name, &slug)
            {
                Ok(workstream) => Response::Workstream {
                    ok: true,
                    workstream,
                },
                Err(e) => err(e),
            },
            Request::CreateProject { name, slug } => {
                match self
                    .store
                    .lock()
                    .unwrap()
                    .create_project_with_slug(&name, slug.as_deref())
                {
                    Ok(project) => Response::Project { ok: true, project },
                    Err(e) => err(e),
                }
            }
            Request::CreateWorkstream {
                project_id,
                name,
                slug,
            } => {
                match self.store.lock().unwrap().create_workstream_with_slug(
                    &project_id,
                    &name,
                    slug.as_deref(),
                ) {
                    Ok(workstream) => Response::Workstream {
                        ok: true,
                        workstream,
                    },
                    Err(e) => err(e),
                }
            }
            Request::SetProjectPriority {
                project_id,
                priority,
            } => {
                match self
                    .store
                    .lock()
                    .unwrap()
                    .set_project_priority(&project_id, priority)
                {
                    Ok(project) => Response::Project { ok: true, project },
                    Err(e) => err(e),
                }
            }
            Request::SetWorkstreamPriority {
                workstream_id,
                priority,
            } => {
                match self
                    .store
                    .lock()
                    .unwrap()
                    .set_workstream_priority(&workstream_id, priority)
                {
                    Ok(workstream) => Response::Workstream {
                        ok: true,
                        workstream,
                    },
                    Err(e) => err(e),
                }
            }
            Request::MoveProject {
                project_id,
                direction,
            } => match self
                .store
                .lock()
                .unwrap()
                .move_project(&project_id, direction)
            {
                Ok(project) => Response::Project { ok: true, project },
                Err(e) => err(e),
            },
            Request::MoveWorkstream {
                workstream_id,
                direction,
            } => match self
                .store
                .lock()
                .unwrap()
                .move_workstream(&workstream_id, direction)
            {
                Ok(workstream) => Response::Workstream {
                    ok: true,
                    workstream,
                },
                Err(e) => err(e),
            },
            Request::AcknowledgeUncertainInput { run_id, expected } => match self
                .store
                .lock()
                .unwrap()
                .acknowledge_uncertain_inputs(&run_id, &expected)
            {
                Ok(run) => Response::Run { ok: true, run },
                Err(error) => err(error),
            },
            Request::DecideTrust {
                run_id,
                request_id,
                allow,
            } => match self.decide_trust(&run_id, &request_id, allow).await {
                Ok(run) => Response::RunView { ok: true, run },
                Err(e) => err(e),
            },
            Request::LaunchRun {
                agent_kind,
                workstream_id,
                cwd,
                cli,
                host,
                prompt,
            } => {
                let launch = match authenticated_settings.map(Ok).unwrap_or_else(|| {
                    self.direct_launch(
                        &workstream_id,
                        &cwd,
                        cli.as_deref(),
                        prompt.as_deref(),
                        host.as_deref(),
                        agent_kind,
                    )
                }) {
                    Ok(v) => v,
                    Err(e) => return err(e),
                };
                let cli = launch.cli.clone();
                let host = launch.host.clone();
                let host = host.as_str();
                let cwd = launch.cwd.clone();
                let agent_kind = launch.agent_kind;
                if host != LOCAL_HOST {
                    if let Err(error) = self.preflight_remote_direct(host, &cwd).await {
                        return err(error);
                    }
                }
                match self
                    .launch_configured(
                        &workstream_id,
                        LaunchSelection {
                            cwd: &cwd,
                            cli: &cli,
                            host,
                            agent_kind,
                        },
                        Some(launch),
                        None,
                    )
                    .await
                {
                    Ok(run) => Response::Run { ok: true, run },
                    Err(e) => err(e),
                }
            }
            Request::Settings => Response::Settings {
                ok: true,
                settings: self.settings_view(),
            },
            Request::SaveSettings { revision, config } => {
                match self.save_settings(revision, config).await {
                    Ok(settings) => Response::Settings { ok: true, settings },
                    Err(error) => err(error),
                }
            }
            Request::Hosts => Response::Hosts {
                ok: true,
                hosts: self.host_views(),
            },
            Request::DismissHost { host_id, outage } => {
                let link = self.remotes.lock().unwrap().get(&host_id).cloned();
                match link {
                    Some(l) => {
                        if let Err(e) = l.dismiss(outage) {
                            return err(e);
                        }
                        Response::Hosts {
                            ok: true,
                            hosts: self.host_views(),
                        }
                    }
                    None => err(anyhow::anyhow!("unknown host {host_id}")),
                }
            }
            Request::RebindHost { host_id, spoke_id } => {
                let link = self.remotes.lock().unwrap().get(&host_id).cloned();
                match link {
                    Some(l) => match l.rebind(&spoke_id).await {
                        Ok(()) => Response::Hosts {
                            ok: true,
                            hosts: self.host_views(),
                        },
                        Err(e) => err(e),
                    },
                    None => err(anyhow::anyhow!("unknown host {host_id}")),
                }
            }
            Request::PreviewDeletion { target } => match self.preview_deletion(&target).await {
                Ok(deletion_preview) => Response::DeletionPreview {
                    ok: true,
                    deletion_preview,
                },
                Err(e) => self.deletion_error(e, &target),
            },
            Request::DeleteRecords {
                expected,
                confirmation,
            } => match self.delete_records(&expected, &confirmation).await {
                Ok(()) => Response::Done { ok: true },
                Err(e) => self.deletion_error(e, &expected.target),
            },
            Request::SetScopeArchived {
                scope,
                archived,
                anyway,
            } => match self.set_scope_archived(&scope, archived, anyway).await {
                Ok(blockers) => Response::ScopeLifecycle {
                    ok: blockers.is_empty(),
                    error: (!blockers.is_empty()).then(|| {
                        "Archive blocked; open the listed runs to resolve these items".into()
                    }),
                    blockers,
                },
                Err(e) => err(e),
            },
            Request::ObserveMcpClient { .. } => err(anyhow::anyhow!(
                "Native client metadata requires its authenticated local bridge connection"
            )),
            Request::DismissExitedApproval {
                run_id,
                expected_exited_ms,
            } => match self
                .store
                .lock()
                .unwrap()
                .dismiss_exited_approval(&run_id, expected_exited_ms)
            {
                Ok(()) => Response::Done { ok: true },
                Err(e) => err(e),
            },
            Request::ConfirmControlRunning {
                run_id,
                request_id,
                expected,
            } => match self
                .confirm_control_running(&run_id, &request_id, expected)
                .await
            {
                Ok(controls) => Response::RunControls { ok: true, controls },
                Err(e) => err(e),
            },
            Request::RunControls { run_id } => match self.run_controls(&run_id).await {
                Ok(controls) => Response::RunControls { ok: true, controls },
                Err(e) => err(e),
            },
            Request::KeepAutoCloseOpen {
                run_id,
                expected_started_ms,
            } => match self
                .keep_auto_close_open(&run_id, expected_started_ms)
                .await
            {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::CloseAutoCloseNow {
                run_id,
                expected_started_ms,
            } => match self.auto_close_execute(&run_id, expected_started_ms).await {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::ControlRun {
                run_id,
                request_id,
                action,
                expected,
            } => match self
                .control_run(&run_id, &request_id, action, expected)
                .await
            {
                Ok(controls) => Response::RunControls { ok: true, controls },
                Err(e) => err(e),
            },
            Request::ArchiveRun { run_id, anyway } => match self.archive_run(&run_id, anyway).await
            {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::ArchiveRunUnverified { run_id } => {
                match self.archive_run_unverified(&run_id).await {
                    Ok(run) => Response::Run { ok: true, run },
                    Err(e) => err(e),
                }
            }
            Request::ArchiveScopeUnverified { scope, anyway } => {
                match self
                    .set_scope_archived_with(&scope, true, anyway, true)
                    .await
                {
                    Ok(blockers) => Response::ScopeLifecycle {
                        ok: blockers.is_empty(),
                        error: (!blockers.is_empty()).then(|| {
                            "Archive blocked; open the listed runs to resolve these items".into()
                        }),
                        blockers,
                    },
                    Err(e) => err(e),
                }
            }
            Request::RestoreRun { run_id } => match self
                .store
                .lock()
                .unwrap()
                .set_run_archived(&run_id, false, false)
            {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::NameRun {
                run_id,
                agent_kind,
                custom_name,
            } => match self.store.lock().unwrap().name_run(
                &run_id,
                agent_kind,
                custom_name.as_deref(),
            ) {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::RunSummariesV1 {
                cursor,
                limit,
                filter,
            } => {
                let (selected, local_outage) = {
                    let store = self.store.lock().unwrap();
                    let local_outage = store.data.host_outages.contains_key(&self.herdr.session);
                    let pending: HashSet<_> = store
                        .data
                        .questions
                        .iter()
                        .filter(|q| q.status.is_open())
                        .map(|q| q.run_id.as_str())
                        .collect();
                    let attention_ids: HashSet<String> = if filter.attention {
                        store
                            .data
                            .runs
                            .iter()
                            .filter(|r| {
                                pending.contains(r.id.as_str())
                                    || r.completion_needs_attention()
                                    || r.attention_since_ms.is_some()
                                    || r.awaiting_owner.is_some()
                                    || r.pending_native_approval()
                                    || r.controls_unsettled()
                                    || claim_attention(&store.data, r)
                                    || !r.unacknowledged_input_ids().is_empty()
                                    || store.data.unresolved_prompt(&r.id)
                                    || (affected_by_outage(
                                        r,
                                        LOCAL_HOST,
                                        &self.herdr.session,
                                        None,
                                    ) && local_outage)
                                    || store.data.hosts.iter().any(|h| {
                                        h.link_status.as_ref().is_some_and(|status| {
                                            status.state != HostState::Connected
                                                && affected_by_outage(
                                                    r,
                                                    &h.id,
                                                    status
                                                        .herdr_session
                                                        .as_deref()
                                                        .unwrap_or_default(),
                                                    h.spoke_id.as_deref(),
                                                )
                                        })
                                    })
                            })
                            .map(|r| r.id.clone())
                            .collect()
                    } else {
                        HashSet::new()
                    };
                    let search = filter.search.as_deref().unwrap_or("").trim().to_lowercase();
                    let search_matches = (!search.is_empty()).then(|| {
                        store
                            .data
                            .runs
                            .iter()
                            .filter(|r| {
                                let workstream = store
                                    .data
                                    .workstreams
                                    .iter()
                                    .find(|w| w.id == r.workstream_id);
                                let project = workstream.and_then(|w| {
                                    store.data.projects.iter().find(|p| p.id == w.project_id)
                                });
                                std::iter::once(r.display_name())
                                    .chain(std::iter::once(r.id.clone()))
                                    .chain(
                                        workstream
                                            .into_iter()
                                            .flat_map(|w| [w.name.clone(), w.slug.clone()]),
                                    )
                                    .chain(
                                        project
                                            .into_iter()
                                            .flat_map(|p| [p.name.clone(), p.slug.clone()]),
                                    )
                                    .any(|name| name.to_lowercase().contains(&search))
                            })
                            .map(|r| r.id.clone())
                            .collect::<HashSet<_>>()
                    });
                    let page = crate::run_list::select(
                        &store.data.runs,
                        cursor.as_deref(),
                        limit,
                        &filter,
                        search_matches.as_ref(),
                        filter.attention.then_some(&attention_ids),
                    )
                    .map(|page| {
                        (
                            page.indices
                                .iter()
                                .map(|&i| store.data.runs[i].clone())
                                .collect::<Vec<_>>(),
                            page.total,
                            page.next_cursor,
                        )
                    });
                    (page, local_outage)
                };
                match selected {
                    Err(e) => err(e),
                    Ok((runs, total, next_cursor)) => {
                        let mut summaries = Vec::new();
                        let mut snapshots = BTreeMap::new();
                        if local_outage {
                            if let Some(snapshot) = self.host_snapshot.lock().unwrap().clone() {
                                snapshots.insert(LOCAL_HOST.to_owned(), snapshot);
                            }
                        }
                        for run in runs {
                            let host = run.host.clone();
                            if !snapshots.contains_key(&host) {
                                snapshots.insert(host.clone(), self.host_panes(&host).await);
                            }
                            summaries.push(self.view(run, &snapshots[&host]).await.into());
                        }
                        Response::RunSummariesV1 {
                            ok: true,
                            version: 1,
                            runs: summaries,
                            total,
                            next_cursor,
                        }
                    }
                }
            }
            Request::RunSummaryV1 { run_id } => match self.recorded_run(&run_id) {
                Ok(run) => {
                    let panes = self.host_panes(&run.host).await;
                    Response::RunSummaryV1 {
                        ok: true,
                        version: 1,
                        run: self.view(run, &panes).await.into(),
                    }
                }
                Err(e) => err(e),
            },
            Request::RunDetailV1 { run_id } => match self.recorded_run(&run_id) {
                Ok(run) => {
                    let panes = self.host_panes(&run.host).await;
                    let mut view = self.view(run, &panes).await;
                    view.owner_prompts = self.store.lock().unwrap().deliveries_for(&run_id);
                    view.send_control = Some(Box::new(self.prompt_gate(&view.run, &panes)));
                    Response::RunView {
                        ok: true,
                        run: view,
                    }
                }
                Err(e) => err(e),
            },
            Request::OwnerPrompts { run_id } => match self.owner_prompts(&run_id).await {
                Ok(response) => response,
                Err(e) => err(e),
            },
            Request::QueueOwnerPrompt {
                run_id,
                request_id,
                content,
            } => match self
                .queue_owner_prompt(&run_id, &request_id, &content)
                .await
            {
                Ok(response) => response,
                Err(e) => err(e),
            },
            Request::EditOwnerPrompt {
                run_id,
                request_id,
                content,
            } => {
                let edited =
                    self.store
                        .lock()
                        .unwrap()
                        .edit_delivery(&run_id, &request_id, &content);
                match edited {
                    Ok(_) => match self.owner_prompts(&run_id).await {
                        Ok(response) => response,
                        Err(e) => err(e),
                    },
                    Err(e) => err(e),
                }
            }
            Request::DropOwnerPrompt { run_id, request_id } => {
                let dropped = self
                    .store
                    .lock()
                    .unwrap()
                    .drop_delivery(&run_id, &request_id);
                match dropped {
                    Ok(_) => match self.owner_prompts(&run_id).await {
                        Ok(response) => response,
                        Err(e) => err(e),
                    },
                    Err(e) => err(e),
                }
            }
            Request::AdoptPane {
                agent_kind,
                workstream_id,
                pane_id,
            } => {
                let kind = agent_kind
                    .unwrap_or_else(|| self.store.lock().unwrap().data.launch_defaults.agent_kind);
                match self.adopt(&workstream_id, &pane_id, kind).await {
                    Ok(run) => Response::Run { ok: true, run },
                    Err(e) => err(e),
                }
            }
            Request::FocusRun { run_id } => match self.focus(&run_id).await {
                Ok(v) => Response::RunView { ok: true, run: v },
                Err(e) => err(e),
            },
            Request::ReportStatus {
                run_id,
                message,
                completed,
                completion_outcome,
            } => {
                self.capture_reporting_session(&run_id).await;
                match self.store.lock().unwrap().report_completion_outcome(
                    &run_id,
                    &message,
                    completed,
                    completion_outcome,
                ) {
                    Ok(run) => Response::Run { ok: true, run },
                    Err(e) => err(e),
                }
            }
            Request::AskQuestion {
                run_id,
                text,
                choices,
            } => {
                self.capture_reporting_session(&run_id).await;
                match self
                    .store
                    .lock()
                    .unwrap()
                    .ask_question(&run_id, &text, &choices)
                {
                    Ok(question) => Response::Question { ok: true, question },
                    Err(e) => err(e),
                }
            }
            Request::AskQuestionBatch {
                run_id,
                request_id,
                questions,
            } => {
                self.capture_reporting_session(&run_id).await;
                match self
                    .store
                    .lock()
                    .unwrap()
                    .ask_question_batch(&run_id, &request_id, questions)
                {
                    Ok(view) => Response::QuestionBatch { ok: true, view },
                    Err(e) => err(e),
                }
            }
            Request::GetQuestionBatch { run_id, batch_id } => {
                match self
                    .store
                    .lock()
                    .unwrap()
                    .question_batch(&run_id, &batch_id)
                {
                    Ok(view) => Response::QuestionBatch { ok: true, view },
                    Err(e) => err(e),
                }
            }
            Request::AnswerQuestionBatch {
                batch_id,
                submission,
            } => {
                let result = self
                    .store
                    .lock()
                    .unwrap()
                    .answer_question_batch(&batch_id, submission);
                match result {
                    Ok(view) => {
                        self.answered.notify_waiters();
                        Response::QuestionBatch { ok: true, view }
                    }
                    Err(e) => err(e),
                }
            }
            Request::WaitAnswer {
                run_id,
                question_id,
                wait_ms,
            } => match self
                .wait_answer(&run_id, &question_id, Duration::from_millis(wait_ms))
                .await
            {
                Ok(question) => Response::Question { ok: true, question },
                Err(e) => err(e),
            },
            Request::AckDelivery {
                run_id,
                question_id,
            } => match self
                .scoped_question(&run_id, &question_id)
                .and_then(|q| self.store.lock().unwrap().confirm_delivery(&q.id))
            {
                Ok(question) => Response::Question { ok: true, question },
                Err(e) => err(e),
            },
            Request::Questions => {
                let store = self.store.lock().unwrap();
                let mut questions = store.data.questions.clone();
                questions.reverse();
                Response::Questions {
                    ok: true,
                    batches: store.data.question_batches.clone(),
                    questions,
                }
            }
            Request::AnswerQuestion {
                question_id,
                answer,
            } => {
                let r = self
                    .store
                    .lock()
                    .unwrap()
                    .answer_question(&question_id, &answer);
                match r {
                    Ok(question) => {
                        self.answered.notify_waiters();
                        Response::Question { ok: true, question }
                    }
                    Err(e) => err(e),
                }
            }
            Request::DismissQuestion { question_id } => {
                match self.dismiss_question(&question_id).await {
                    Ok(question) => Response::Question { ok: true, question },
                    Err(e) => err(e),
                }
            }
            Request::DismissQuestionBatch { batch_id } => {
                match self.dismiss_question_batch(&batch_id).await {
                    Ok(view) => Response::QuestionBatch { ok: true, view },
                    Err(e) => err(e),
                }
            }
            Request::DismissHostWarning { outage_id } => match self
                .store
                .lock()
                .unwrap()
                .dismiss_host_outage(&self.herdr.session, &outage_id)
            {
                Ok(()) => Response::HostWarningDismissed {
                    ok: true,
                    outage_id,
                },
                Err(e) => err(e),
            },
            Request::Panes => {
                let observation = {
                    let mut active = self.host_observations.lock().unwrap();
                    active.upgrade().unwrap_or_else(|| {
                        let observation = Arc::new(tokio::sync::OnceCell::new());
                        *active = Arc::downgrade(&observation);
                        observation
                    })
                };
                // If the initializer is cancelled, one waiter performs the
                // observation. Only overlapping requests share the result.
                let snapshot = observation
                    .get_or_init(|| async {
                        let snapshot = self.herdr.panes().await;
                        *self.host_snapshot.lock().unwrap() = Some(snapshot.clone());
                        snapshot
                    })
                    .await
                    .clone();
                self.record_attention_observation(LOCAL_HOST, &snapshot);
                let (panes, error) = match snapshot {
                    Ok(p) => (Some(p), None),
                    Err(e) => (None, Some(e)),
                };
                let mut store = self.store.lock().unwrap();
                let outage = match store.observe_host(&self.herdr.session, error.is_some()) {
                    Ok(outage) => outage,
                    Err(e) => return err(e),
                };
                let affected_run_ids = if error.is_some() {
                    store
                        .data
                        .runs
                        .iter()
                        .filter(|r| affected_by_outage(r, LOCAL_HOST, &self.herdr.session, None))
                        .map(|r| r.id.clone())
                        .collect()
                } else {
                    vec![]
                };
                let tracked_panes = panes
                    .iter()
                    .flatten()
                    .filter_map(|pane| {
                        store
                            .data
                            .runs
                            .iter()
                            .find(|run| tracks_local_pane(run, pane, &self.herdr.session))
                            .map(|run| (pane.pane_id.clone(), run.id.clone()))
                    })
                    .collect();
                Response::Panes {
                    ok: true,
                    herdr_session: self.herdr.session.clone(),
                    panes,
                    error,
                    outage,
                    affected_run_ids,
                    tracked_panes,
                }
            }
        }
    }
}

fn affected_by_outage(run: &Run, host: &str, session: &str, pin: Option<&str>) -> bool {
    run.host == host
        && run.herdr_session == session
        && run.spoke_id.as_deref() == pin
        && run.status != RunStatus::Failed
        && run.archived_ms.is_none()
        && run.completed_ms.is_none()
}

fn tracks_local_pane(r: &Run, pane: &Pane, session: &str) -> bool {
    r.host == LOCAL_HOST
        && r.herdr_session == session
        && matches!(r.status, RunStatus::Running | RunStatus::Launching)
        && r.pane_id.as_deref() == Some(pane.pane_id.as_str())
        && r.terminal_id == pane.terminal_id
        && (r.status != RunStatus::Running
            || r.agent_session.is_none()
            || pane.agent_session.is_none()
            || r.agent_session == pane.agent_session)
}

/// How often each remote host is checked.
const HOST_POLL: Duration = Duration::from_secs(2);
/// A verified exit is finished (pane closed, run archived) only while it is this recent.
const EXIT_FINISH_WINDOW_MS: u64 = 10 * 60_000;

/// Keep every link checked, and reconcile uncertain launches once it is back.
async fn monitor(hub: Arc<Hub>) {
    let mut tasks = tokio::task::JoinSet::new();
    let local = hub.clone();
    tasks.spawn(async move {
        loop {
            let response = local.handle(Request::Panes).await;
            if let Response::Err { error, .. } = response {
                eprintln!("local host observation failed: {error}");
            }
            local.finish_exits().await;
            tokio::time::sleep(HOST_POLL).await;
        }
    });
    let mut monitored: BTreeMap<String, Arc<Link>> = BTreeMap::new();
    loop {
        let snapshot = hub.remotes.lock().unwrap().clone();
        for (id, link) in snapshot {
            if monitored
                .get(&id)
                .is_some_and(|old| Arc::ptr_eq(old, &link))
            {
                continue;
            }
            monitored.insert(id.clone(), link.clone());
            let (id, link, hub) = (id.clone(), link.clone(), hub.clone());
            tasks.spawn(async move {
                loop {
                    if !hub
                        .remotes
                        .lock()
                        .unwrap()
                        .get(&id)
                        .is_some_and(|current| Arc::ptr_eq(current, &link))
                    {
                        break;
                    }
                    let was_connected = link.is_connected();
                    if link.ping().await {
                        if !was_connected {
                            let ids: HashSet<_> = hub
                                .store
                                .lock()
                                .unwrap()
                                .data
                                .runs
                                .iter()
                                .filter(|r| r.host == id)
                                .map(|r| r.id.clone())
                                .collect();
                            hub.reconcile_retries
                                .lock()
                                .unwrap()
                                .retain(|run, _| !ids.contains(run));
                        }
                        hub.sync_remote_host(&id, &link).await;
                        hub.reconcile_host(&id, &link).await;
                        let panes = hub.host_panes(&id).await;
                        hub.record_attention_observation(&id, &panes);
                    }
                    tokio::time::sleep(HOST_POLL).await;
                }
            });
        }
        monitored.retain(|id, _| hub.remotes.lock().unwrap().contains_key(id));
        tokio::time::sleep(HOST_POLL).await;
        while let Some(result) = tasks.try_join_next() {
            if let Err(error) = result {
                std::panic::resume_unwind(error.into_panic());
            }
        }
    }
}

impl Hub {
    async fn verify_workflow_host(
        &self,
        settings: &crate::workflow::EffectiveLaunch,
    ) -> Result<()> {
        self.ensure_host_connected(&settings.host, "workflow execution host is unavailable")?;
        let endpoint = self.herdr_for(&settings.host)?;
        if let Herdr::Remote(_) = &endpoint {
            anyhow::ensure!(
                settings.cli == "claude",
                "remote workflows currently support Claude Code only"
            );
        }
        anyhow::ensure!(
            endpoint
                .directory_exists(&settings.cwd)
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?,
            "project checkout is unavailable on {}: {}",
            settings.host,
            settings.cwd
        );
        Ok(())
    }

    async fn sync_remote_host(self: &Arc<Self>, host: &str, link: &Arc<Link>) {
        let Some(spoke) = link.pinned() else { return };
        let Ok(endpoint) = self.herdr_for(host) else {
            return;
        };
        let Some(target) = endpoint.target() else {
            return;
        };
        let session = target.session.clone();
        // Bind the selection, private answer transmit, and event acknowledgment
        // to this exact registered spoke/session. Rebinding cannot retarget a batch.
        let identity = crate::host::RequestIdentity {
            id: "agent-sync",
            spoke: Some(&spoke),
            session: &session,
            target: Some(&target),
        };
        let retired: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .data
            .retired_runs
            .iter()
            .filter(|(_, r)| {
                r.remote_pending
                    && r.host == host
                    && r.spoke_id.as_deref() == Some(spoke.as_str())
                    && r.target.as_ref() == Some(&target)
            })
            .take(crate::remote_mcp::SYNC_ITEMS)
            .map(|(id, _)| id.clone())
            .collect();
        if !retired.is_empty() {
            match link.retire_agents(&identity, retired.clone()).await {
                Ok(()) => {
                    if let Err(error) = self.store.lock().unwrap().complete_retirements(&retired) {
                        eprintln!("Remote retirement acknowledgment pending: {error:#}");
                    }
                }
                Err(error) => eprintln!(
                    "Remote capability retirement pending for {host}: {}",
                    error.message
                ),
            }
        }
        let binding = format!("{spoke}:{session}");
        let (answers, after) = {
            let store = self.store.lock().unwrap();
            let mut answers = Vec::new();
            for q in &store.data.questions {
                if store
                    .data
                    .remote_answer_receipts
                    .contains(&format!("{binding}:{}", q.id))
                {
                    continue;
                }
                if q.status == QuestionStatus::Dismissed {
                    continue;
                }
                let Some(answer) = q.answer.clone() else {
                    continue;
                };
                let run = store.data.runs.iter().find(|r| {
                    r.id == q.run_id
                        && r.exited_ms.is_none()
                        && r.control_actions.iter().all(|a| !a.unsettled())
                        && r.archived_ms.is_none()
                        && r.host == host
                        && r.spoke_id.as_deref() == Some(spoke.as_str())
                        && r.herdr_session == session
                        && r.herdr_target.as_ref() == Some(&target)
                });
                let Some(run) = run else { continue };
                answers.push(crate::remote_mcp::RemoteAnswer {
                    run_id: run.id.clone(),
                    question_id: q.id.clone(),
                    note: q.note.clone(),
                    shared_note: q.shared_note.clone(),
                    batch_id: q.batch_id.clone(),
                    answer,
                });
                if answers.len() > crate::remote_mcp::SYNC_ITEMS
                    || serde_json::to_vec(&answers).unwrap().len()
                        > crate::remote_mcp::SYNC_BYTES / 2
                {
                    answers.pop();
                    break;
                }
            }
            (
                answers,
                store
                    .data
                    .remote_sync_cursors
                    .get(&binding)
                    .copied()
                    .unwrap_or(0),
            )
        };
        let page = match link
            .sync_agents(&identity, Vec::new(), answers, after)
            .await
        {
            Ok(page) => page,
            Err(e) => {
                eprintln!(
                    "could not sync execution-host MCP for {host}: {}",
                    e.message
                );
                return;
            }
        };
        let mut acks = Vec::new();
        for event in page.events {
            let result =
                {
                    let mut store = self.store.lock().unwrap();
                    if store.data.retired_runs.get(&event.run_id).is_some_and(|r| {
                        r.host == host
                            && r.spoke_id.as_deref() == Some(spoke.as_str())
                            && r.target.as_ref() == Some(&target)
                    }) {
                        Ok(()) // Retired capability: acknowledge disposal, without importing payload.
                    } else if store.data.runs.iter().any(|run| {
                        run.id == event.run_id && run.herdr_target.as_ref() == Some(&target)
                    }) {
                        store.apply_remote_event(host, &spoke, &session, &event)
                    } else {
                        Err(anyhow::anyhow!("remote event target is missing or changed"))
                    }
                };
            match result {
                Ok(()) => acks.push(event.id),
                Err(e) => {
                    eprintln!("remote event retained for {host}: {e:#}");
                    continue;
                }
            }
        }
        // Only retire saved answers after the spoke durably receipts them.
        if let Err(e) = self.store.lock().unwrap().checkpoint_remote_sync(
            &binding,
            page.next,
            &page.answer_receipts,
        ) {
            eprintln!("remote MCP receipt checkpoint pending for {host}: {e:#}");
            return;
        }
        if !acks.is_empty() {
            if let Err(e) = link.sync_agents(&identity, acks, Vec::new(), after).await {
                eprintln!(
                    "remote MCP acknowledgment pending for {host}: {}",
                    e.message
                );
            }
        }
    }

    /// Settle `unknown` runs of a reconnected host from the spoke's journal and
    /// Herdr's live state. Never repeats a launch: an outcome that cannot be
    /// established stays `unknown`. A proven start may resume its unsent task.
    async fn reconcile_host(self: &Arc<Self>, host: &str, link: &Arc<Link>) {
        let pinned = link.pinned();
        let observed_target = link.status().herdr_target;
        let server_session = link.status().herdr_session.unwrap_or_default();
        let runs: Vec<Run> = self
            .store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .filter(|r| {
                r.host == host
                    && r.status == RunStatus::Unknown
                    && r.spoke_id == pinned
                    && r.herdr_session == server_session
                    && r.herdr_target.is_some()
                    && r.herdr_target == observed_target
            })
            .cloned()
            .collect();
        let active: HashSet<_> = self
            .store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .filter(|r| r.status == RunStatus::Unknown)
            .map(|r| r.id.clone())
            .collect();
        self.reconcile_retries
            .lock()
            .unwrap()
            .retain(|id, _| active.contains(id));
        for run in runs {
            {
                let now = tokio::time::Instant::now();
                let mut retries = self.reconcile_retries.lock().unwrap();
                if retries.get(&run.id).is_some_and(|(next, _)| *next > now) {
                    continue;
                }
                let delay = retries
                    .get(&run.id)
                    .map(|(_, delay)| (*delay * 2).min(Duration::from_secs(30)))
                    .unwrap_or(HOST_POLL);
                retries.insert(run.id.clone(), (now + delay, delay));
            }

            let Ok(tab) = link.outcome(&format!("{}:tab", run.id)).await else {
                return; // the link dropped again; try next time
            };
            let herdr = Herdr::Remote(link.clone());
            let label = recorded_continuation_label(&run);
            let cli = cli_label(&run.cli);
            let update = |status: RunStatus, detail: String, tab: Option<NewTab>| {
                let same_pane = tab
                    .as_ref()
                    .is_none_or(|t| run.pane_id.as_deref() == Some(t.pane_id.as_str()));
                if run.status == status && run.detail == detail && same_pane {
                    return;
                }
                self.set(&run.id, |r| {
                    r.status = status;
                    r.detail = detail;
                    if let Some(t) = tab {
                        r.pane_id = Some(t.pane_id);
                        r.terminal_id = t.terminal_id;
                    }
                });
            };
            match tab {
                Outcome::Unrecorded => update(
                    RunStatus::Unknown,
                    "Launch outcome unknown: the spoke has no recorded outcome yet. Drover will not repeat this launch".into(),
                    None,
                ),
                Outcome::Done(Err(e)) => {
                    if matches!(e.kind.as_str(),"timeout"|"ambiguous"|"link_lost"|"bad_output"|"signal") {
                        let found=herdr.find_tab_pane(&label).await.ok().flatten();
                        update(RunStatus::Unknown,format!("Launch outcome unknown: tab creation has no confirmed result: {}",e.message),found);
                    } else {update(RunStatus::Failed,format!("Confirmed after reconnecting: the tab was not created: {}",e.message),None);}
                },
                Outcome::Started => {
                    // Created or not, only the live session can say.
                    match herdr.find_tab_pane(&label).await {
                        Ok(Some(t)) => update(
                            RunStatus::Unknown,
                            format!("Launch outcome unknown: the spoke stopped mid-launch. A tab exists; open it to see whether {cli} started."),
                            Some(t),
                        ),
                        Ok(None) => update(
                            RunStatus::Unknown,
                            "Launch outcome unknown: the tab request has no recorded outcome; no tab is visible yet. Drover will not repeat it.".into(),
                            None,
                        ),
                        Err(_) => return,
                    }
                }
                Outcome::Done(Ok(data)) => {
                    let Some(tab)=tab_from(&data) else{continue};
                    // A created terminal never proves that our agent started.
                    // Require a successful recorded start and the same conversation.
                    let start=match link.outcome(&format!("{}:start",run.id)).await {Ok(outcome)=>outcome,Err(_)=>return};
                    let Ok(panes)=herdr.panes().await else{return};
                    let continuity=reconciled_session(&run,&tab,&start,&panes);
                    if let Some(session)=continuity {
                        let session=Some(session);
                        self.set(&run.id,|r|{if r.pin_session(session){r.status=RunStatus::Running;r.detail=format!("{cli} is running in its recorded conversation (confirmed after reconnecting)");r.pane_id=Some(tab.pane_id);r.terminal_id=tab.terminal_id;}});
                        self.resume_first_prompt(&run.id);
                    } else if matches!(&start, Outcome::Done(Err(e)) if e.kind == "agent_pane_busy") {
                        // Herdr refused before starting anything; the live path
                        // records the same refusal as Failed.
                        let message = match &start {
                            Outcome::Done(Err(e)) => e.message.clone(),
                            _ => String::new(),
                        };
                        update(
                            RunStatus::Failed,
                            format!("Agent was not started: {message}"),
                            Some(tab),
                        );
                    } else if matches!(&start, Outcome::Done(Err(e)) if e.kind == "line_limit") {
                        // Herdr refused the line before queuing input; same mapping as live.
                        let message = match &start {
                            Outcome::Done(Err(e)) => e.message.clone(),
                            _ => String::new(),
                        };
                        self.set(&run.id, |r| {
                            record_line_limit_refusal(r, false, &message);
                            r.pane_id = Some(tab.pane_id.clone());
                            r.terminal_id = tab.terminal_id.clone();
                        });
                    } else {
                        let detail = match &start {
                            Outcome::Done(Err(error)) if error.kind != "link_lost" => {
                                if run.detail.is_empty() { format!("Launch outcome unknown: {}", error.message) } else { run.detail.clone() }
                            }
                            _ if run.detail.contains("declined or closed") || run.detail.contains("during startup") => run.detail.clone(),
                            _ => "Launch outcome unknown: recorded start and current conversation continuity are not both verified. Drover will not start it again.".into(),
                        };
                        update(RunStatus::Unknown, detail, Some(tab));
                    }
                }
            }
        }
    }
}

/// Herdr refused the launch line before queuing input, so the command never ran.
/// A fresh start is then proven never started. A resume reuses a run whose
/// original agent did run, so it records the failure without that proof.
fn record_line_limit_refusal(run: &mut Run, resumed: bool, message: &str) {
    run.status = RunStatus::Failed;
    run.start_refused_before_input = !resumed;
    run.detail = format!(
        "{} refused before any input reached the shell: {message}",
        if resumed { "Resume" } else { "Launch" }
    );
}

/// The request of the latest continuation when it is a resume.
fn resume_request(run: &Run) -> Option<&str> {
    run.continuations
        .last()
        .filter(|a| a.preview.action == crate::continuation::Action::Resume)
        .map(|a| a.request_id.as_str())
}

/// The label the next create for this run uses: a resume tab adds the request.
fn continuation_label(run: &Run) -> String {
    match resume_request(run) {
        Some(request) => format!("{} resume {request}", launch_tab_label(run)),
        None => launch_tab_label(run),
    }
}

/// The label the latest create for this run was made with, for finding a tab
/// whose creation outcome is unknown.
fn recorded_continuation_label(run: &Run) -> String {
    let Some(request) = resume_request(run) else {
        return recorded_launch_tab_label(run);
    };
    let legacy = || format!("{} {} resume {request}", run.cli, run.id);
    let Some(recorded) = &run.resume_tab_label else {
        return legacy();
    };
    // Unchanged since the request: exactly the label this request would use.
    if *recorded == continuation_label(run) {
        return recorded.clone();
    }
    // The name can change before the create is looked up, so a recorded label
    // is also accepted when it ends with this request. A hub that died after
    // appending this resume but before recording its label still holds the
    // previous resume's, and one request id can end with another's, so the
    // recorded label must not belong to an earlier request.
    let earlier = |before: &str, other: &str| before.ends_with(&format!(" resume {other}"));
    let ours = recorded
        .strip_suffix(&format!(" resume {request}"))
        .is_some_and(|before| {
            !before.is_empty()
                && !run.continuations[..run.continuations.len() - 1]
                    .iter()
                    .any(|a| earlier(before, &a.request_id) || earlier(recorded, &a.request_id))
        });
    if ours {
        recorded.clone()
    } else {
        legacy()
    }
}

/// Longest accepted request line, in bytes, including the newline.
const MAX_LINE: u64 = 1 << 20;

fn oversized_line() -> Response {
    Response::Err {
        ok: false,
        error: format!("request line exceeds {MAX_LINE} bytes"),
    }
}

async fn reply(w: &mut tokio::net::unix::OwnedWriteHalf, resp: &Response) -> Result<()> {
    let mut out = serde_json::to_vec(resp)?;
    out.push(b'\n');
    w.write_all(&out).await?;
    Ok(())
}

/// Pipelined requests stay buffered until the current request completes.
async fn hung_up(r: &mut BufReader<tokio::net::unix::OwnedReadHalf>) {
    match r.fill_buf().await {
        Ok([]) => {
            // A held-open request still needs cancellation on full disconnect.
            // A zero-byte write distinguishes that from closing only the
            // request side, without adding bytes to the reply.
            let stream = r.get_ref().as_ref();
            loop {
                if stream.writable().await.is_err() {
                    return;
                }
                match stream.try_write(&[]) {
                    Err(error) if error.kind() != std::io::ErrorKind::WouldBlock => return,
                    _ => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        }
        Err(_) => {}
        Ok(_) => std::future::pending::<()>().await,
    }
}

async fn serve_conn(hub: Arc<Hub>, stream: UnixStream) -> Result<()> {
    let peer = stream.peer_cred().ok();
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
            reply(&mut w, &oversized_line()).await?;
            return Ok(());
        }
        let resp = match serde_json::from_slice::<Request>(&buf) {
            // A client that hangs up mid-request (a cancelled agent call) must
            // not leave its handler waiting, or consume an answer unseen.
            Ok(Request::ObserveMcpClient { hello }) => {
                let result = match peer
                    .as_ref()
                    .and_then(|p| p.pid().map(|pid| (pid, p.uid())))
                {
                    Some((pid, uid)) if pid > 0 && uid == unsafe { libc::geteuid() } => {
                        hub.observe_mcp_client(hello, pid as u32, uid).await
                    }
                    _ => Err(anyhow::anyhow!("Native peer process identity unavailable")),
                };
                match result {
                    Ok(()) => Response::Done { ok: true },
                    Err(e) => Response::Err {
                        ok: false,
                        error: e.to_string(),
                    },
                }
            }
            Ok(req @ (Request::WaitAnswer { .. } | Request::DecideTrust { .. })) => {
                tokio::select! {
                    resp = hub.handle(req) => resp,
                    () = hung_up(&mut r) => return Ok(()),
                }
            }
            Ok(req) => hub.handle(req).await,
            Err(e) => Response::Err {
                ok: false,
                error: format!("bad request: {e}"),
            },
        };
        reply(&mut w, &resp).await?;
    }
}

/// Each callback belongs to one configured route. Removed/replaced links can
/// finish an observation, but cannot enroll or overwrite the current route.
fn configured_link(
    store: &Arc<Mutex<Store>>,
    cfg: RemoteConfig,
    target: Option<crate::herdr::HerdrTarget>,
) -> Arc<Link> {
    let epoch = crate::random_hex(12);
    let (pinned, saved) = {
        let mut store = store.lock().unwrap();
        let host = if let Some(index) = store.data.hosts.iter().position(|h| h.id == cfg.id) {
            &mut store.data.hosts[index]
        } else {
            store.data.hosts.push(crate::state::HostRecord {
                id: cfg.id.clone(),
                target: cfg.target.clone(),
                spoke_id: None,
                link_status: None,
                herdr_target: None,
            });
            store.data.hosts.last_mut().unwrap()
        };
        host.target = cfg.target.clone();
        if let Some(target) = target {
            host.herdr_target = Some(target);
        }
        let values = (host.spoke_id.clone(), host.link_status.clone());
        store
            .data
            .remote_config_epochs
            .insert(cfg.id.clone(), epoch.clone());
        values
    };
    let (st, id, key) = (store.clone(), cfg.id.clone(), epoch.clone());
    let save_pin: crate::host::PinSaver = Box::new(move |pin| {
        let mut store = st.lock().unwrap();
        anyhow::ensure!(
            store.data.remote_config_epochs.get(&id) == Some(&key),
            "host route was replaced; obsolete enrollment refused"
        );
        store.set_host_pin(&id, pin)
    });
    let (st, id, key) = (store.clone(), cfg.id.clone(), epoch);
    let save_status: crate::host::StatusSaver = Box::new(move |status| {
        let mut store = st.lock().unwrap();
        anyhow::ensure!(
            store.data.remote_config_epochs.get(&id) == Some(&key),
            "host route was replaced; obsolete observation refused"
        );
        store.set_host_status(&id, status)
    });
    Link::new(cfg, pinned, saved, save_pin, save_status)
}

/// Serve on an already-bound listener until the task is dropped.
pub async fn run(
    listener: BoundSocket,
    store: Store,
    herdr: HerdrClient,
    mcp: McpSetup,
    remotes: Vec<RemoteConfig>,
) -> Result<()> {
    let dir = mcp
        .dir
        .parent()
        .context("MCP directory has no state parent")?;
    let mut settings = crate::settings::Settings::open(dir, Default::default())?;
    settings.active_restart.herdr_bin = herdr.bin.clone();
    settings.active_restart.herdr_session = herdr.session.clone();
    run_configured(listener, store, herdr, mcp, remotes, settings).await
}

pub async fn run_configured(
    listener: BoundSocket,
    store: Store,
    herdr: HerdrClient,
    mcp: McpSetup,
    remotes: Vec<RemoteConfig>,
    settings: crate::settings::Settings,
) -> Result<()> {
    let mut store = store;
    let config = settings.effective();
    store.data.launch_defaults = config.defaults.clone();
    // Config is authoritative once the owner has selected Local, including an
    // explicit Automatic choice. Untouched legacy Core identity is preserved.
    // Neither path rewrites a historical run's recorded target.
    if config.local_target_selected || config.local_target.is_some() {
        store.data.local_herdr_target = Some(
            config
                .local_target
                .clone()
                .unwrap_or_else(|| herdr.target()),
        );
    } else if store
        .data
        .local_herdr_target
        .as_ref()
        .is_none_or(|t| t.backend == crate::herdr::HerdrBackend::Tui)
    {
        store.data.local_herdr_target = Some(herdr.target());
    }
    store.save()?;
    let store = Arc::new(Mutex::new(store));
    let mut links = BTreeMap::new();
    for cfg in remotes {
        let target = config
            .hosts
            .get(&cfg.id)
            .and_then(|host| host.herdr_target.clone());
        links.insert(cfg.id.clone(), configured_link(&store, cfg, target));
    }
    let hub = Arc::new(Hub {
        authentication: Default::default(),
        authentication_admissions: Default::default(),
        authentication_confirmations: Default::default(),
        store,
        herdr,
        remotes: Mutex::new(links),
        settings: Mutex::new(settings),
        mcp,
        answered: tokio::sync::Notify::new(),
        client_versions: Mutex::default(),
        auto_close_graces: Mutex::default(),
        interactions: tokio::sync::Mutex::new(()),
        workspace_lock: tokio::sync::Mutex::new(()),
        host_observations: Mutex::new(Weak::new()),
        host_snapshot: Mutex::new(None),
        github_observations: tokio::sync::Mutex::new(()),
        github_session: Default::default(),
        github_checked: Default::default(),
        github_pressed: Default::default(),
        reconcile_retries: Default::default(),
        absences: Default::default(),
        source_launches: Default::default(),
        source_observations: Mutex::new(HashMap::new()),
        local_map_reads: Arc::default(),
        active_waits: Mutex::new(HashMap::new()),
        resuming_prompts: Mutex::new(HashSet::new()),
        wake_claim_failures_logged: Mutex::default(),
        history_reader: Arc::new(tokio::sync::Mutex::new(crate::history::Reader::default())),
    });
    // Store::open preserves Running and turns interrupted input intents into
    // DeliveryUnknown. Only an explicit None can resume after this crash gap.
    let recorded: Vec<_> = hub
        .store
        .lock()
        .unwrap()
        .data
        .runs
        .iter()
        .map(|r| r.id.clone())
        .collect();
    for id in recorded {
        hub.resume_first_prompt(&id);
    }
    for sweep in [SourceSweep::RefreshMaps, SourceSweep::ReleaseClaims] {
        tokio::spawn(hub.clone().run_source_sweep(sweep, Duration::from_secs(5)));
    }
    let observing = hub.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if let Err(error) = observing.refresh_github().await {
                eprintln!(
                    "GitHub refresh unavailable; last-known observations retained: {error:#}"
                );
            }
        }
    });
    let waking = hub.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            waking.wake_saved_answers().await;
            waking.deliver_owner_prompts().await;
        }
    });
    let closing = hub.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            closing.auto_close_tick().await;
        }
    });
    let markview = hub.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            markview.markview_sweep().await;
        }
    });
    tokio::spawn(monitor(hub.clone()));
    loop {
        let (stream, _) = crate::accept_unix(&listener).await;
        let hub = hub.clone();
        tokio::spawn(async move {
            if let Err(e) = serve_conn(hub, stream).await {
                eprintln!("daemon connection error: {e:#}");
            }
        });
    }
}

/// One lock per artifact so concurrent opens cannot start duplicate sessions.
fn markview_open_lock(artifact: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        std::sync::OnceLock::new();
    LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(artifact.to_string())
        .or_default()
        .clone()
}

/// Reviews whose exit code this process is still waiting to read.
fn markview_waiters() -> &'static Mutex<HashSet<String>> {
    static WAITERS: std::sync::OnceLock<Mutex<HashSet<String>>> = std::sync::OnceLock::new();
    WAITERS.get_or_init(Default::default)
}

/// Prepare and lock a daemon state directory for its full lifetime.
pub fn lock_state_directory(dir: &Path, name: &str, role: &str) -> Result<std::fs::File> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {role} state directory {}", dir.display()))?;
    let metadata = std::fs::metadata(dir)
        .with_context(|| format!("checking {role} state directory {}", dir.display()))?;
    // SAFETY: geteuid reads the current process's effective user ID.
    let uid = unsafe { libc::geteuid() };
    anyhow::ensure!(
        metadata.uid() == uid && metadata.mode() & 0o022 == 0,
        "{role} state directory must be owned by the current user and writable only by its owner: {} (mode {:04o}, owner UID {}, current UID {uid}). If you own it, run chmod go-w -- <state-directory>",
        dir.display(),
        metadata.mode() & 0o7777,
        metadata.uid()
    );
    let path = dir.join(name);
    match crate::startup::lock_file(&path) {
        Ok(Some(file)) => Ok(file),
        Ok(None) => anyhow::bail!("a {role} is already using {}", dir.display()),
        Err(crate::startup::LockFailure::Open(error)) => Err(error)
            .with_context(|| format!("opening {role} state lock {}", path.display())),
        Err(crate::startup::LockFailure::Lock(error)) => Err(error).with_context(|| {
            format!(
                "locking {role} state directory {}: the state directory needs a filesystem with flock support (NFSv3 without a lock manager and some FUSE mounts lack it); use a local --state-dir (for a spoke, also pass --spoke-socket to the hub)",
                dir.display()
            )
        }),
    }
}

/// Leases written by earlier builds were `dev:ino:sec:nsec`; keep recognising
/// them by dropping the device number.
fn lease_identity(recorded: &str) -> String {
    let fields: Vec<&str> = recorded.trim().split(':').collect();
    if fields.len() == 4 {
        fields[1..].join(":")
    } else {
        recorded.trim().to_owned()
    }
}

/// A published listener and the lease that protects its pathname.
#[derive(Debug)]
pub struct BoundSocket {
    listener: UnixListener,
    _lease: std::fs::File,
}

impl std::ops::Deref for BoundSocket {
    type Target = UnixListener;

    fn deref(&self) -> &Self::Target {
        &self.listener
    }
}

pub fn bind(socket: &Path) -> Result<BoundSocket> {
    bind_role(socket, "hub daemon")
}

pub fn bind_spoke(socket: &Path) -> Result<BoundSocket> {
    bind_role(socket, "spoke")
}

fn bind_role(socket: &Path, role: &str) -> Result<BoundSocket> {
    use std::io::{Read, Seek, Write};

    let socket = canonical_socket_path(socket)?;
    let mut name = std::ffi::OsString::from(".drover-");
    name.push(socket.file_name().context("socket path needs a filename")?);
    name.push(".lock");
    let lease_path = socket.with_file_name(name);
    let mut lease = match crate::startup::lock_file(&lease_path) {
        Ok(Some(lease)) => lease,
        Ok(None) => anyhow::bail!("a {role} is already listening on {}", socket.display()),
        Err(crate::startup::LockFailure::Open(error)) => {
            return Err(error)
                .with_context(|| format!("opening socket lock {}", lease_path.display()))
        }
        Err(crate::startup::LockFailure::Lock(error)) => {
            return Err(error).with_context(|| {
                format!(
                    "locking socket {}: the socket directory needs a filesystem with flock support; use a local --state-dir or --socket (for a spoke, also pass --spoke-socket to the hub)",
                    socket.display()
                )
            })
        }
    };
    let mut previous = String::new();
    let _ = (&mut lease).take(256).read_to_string(&mut previous);
    let previous = lease_identity(&previous);
    // The identity is durable before the socket is published, so a kill at any
    // point leaves a lease that recognises the socket or no socket at all.
    let listener = bind_with(
        &socket,
        role,
        &previous,
        |identity| {
            lease.rewind()?;
            lease.set_len(0)?;
            lease.write_all(identity.as_bytes())?;
            lease.sync_data()?;
            Ok(())
        },
        || {},
    )?;
    Ok(BoundSocket {
        listener,
        _lease: lease,
    })
}

fn canonical_socket_path(socket: &Path) -> Result<std::path::PathBuf> {
    let validate_length = |socket: &Path| -> Result<()> {
        // sockaddr_un limits: 104 bytes on macOS, 108 on Linux (including NUL).
        if socket.as_os_str().len() >= 100 {
            anyhow::bail!(
                "socket path is too long for a Unix socket ({} bytes): {}\nUse a shorter --state-dir or pass --socket with a shorter path",
                socket.as_os_str().len(),
                socket.display()
            );
        }
        Ok(())
    };
    validate_length(socket)?;
    // MCP clients use the absolute canonical address, so validate and bind
    // that address before advertising a healthy hub or spoke.
    let parent = socket
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canonical = std::fs::canonicalize(parent)
        .with_context(|| format!("resolving socket directory {}", parent.display()))?
        .join(socket.file_name().context("socket path needs a filename")?);
    validate_length(&canonical)?;
    Ok(canonical)
}

/// Inode and modification time. Not ctime: chmod, chown and linking change it,
/// and the staged socket is hard-linked into place after recording. Not the
/// device number either: a remount or re-attached volume renumbers it, and the
/// lease file beside the socket already scopes the identity to one directory.
fn socket_identity(metadata: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!(
        "{}:{}:{}",
        metadata.ino(),
        metadata.mtime(),
        metadata.mtime_nsec()
    )
}

fn bind_with(
    socket: &Path,
    role: &str,
    previous_identity: &str,
    record_identity: impl FnOnce(&str) -> Result<()>,
    before_publish: impl FnOnce(),
) -> Result<UnixListener> {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};

    let refuse_unleased = || {
        anyhow::anyhow!(
            "Unleased socket at {}; stop the old {role}, remove the socket, then retry",
            socket.display()
        )
    };
    match std::fs::symlink_metadata(socket) {
        Ok(metadata) => {
            anyhow::ensure!(
                metadata.file_type().is_socket(),
                "refusing to replace a non-socket path: {}",
                socket.display()
            );
            // An empty lease file (including one created by a refused bind) is
            // not proof. Legacy listeners never cooperated with our lock.
            if socket_identity(&metadata) != previous_identity {
                return Err(refuse_unleased());
            }
            match std::os::unix::net::UnixStream::connect(socket) {
                Ok(_) => anyhow::bail!("a {role} is already listening on {}", socket.display()),
                Err(error) if error.kind() == ConnectionRefused => {
                    match std::fs::symlink_metadata(socket) {
                        Ok(current) if socket_identity(&current) == previous_identity => {
                            std::fs::remove_file(socket)?;
                        }
                        Err(error) if error.kind() == NotFound => {}
                        Ok(_) => return Err(refuse_unleased()),
                        Err(error) => return Err(error.into()),
                    }
                }
                Err(error) if error.kind() == NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("probing {}", socket.display()))
                }
            }
        }
        Err(error) if error.kind() == NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // Publish only a chmod'ed socket. Binding in a private staging directory
    // avoids a process-global umask change while other async tasks create files.
    struct Staging(std::path::PathBuf);
    impl Drop for Staging {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.join("s"));
            let _ = std::fs::remove_dir(&self.0);
        }
    }
    let staging = loop {
        let path = socket
            .parent()
            .unwrap()
            .join(format!(".d{}", crate::random_hex(2)));
        let temporary = path.join("s");
        // SAFETY: sockaddr_un contains only integers and a byte array.
        let address = unsafe { std::mem::zeroed::<libc::sockaddr_un>() };
        anyhow::ensure!(
            temporary.as_os_str().len() < address.sun_path.len(),
            "staging socket path is too long for {} ({} bytes); use a shorter socket directory",
            socket.display(),
            temporary.as_os_str().len()
        );
        match std::fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => break Staging(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("creating socket staging directory {}", path.display())
                })
            }
        }
    };
    let temporary = staging.0.join("s");
    let listener =
        UnixListener::bind(&temporary).with_context(|| format!("binding {}", socket.display()))?;
    std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))?;
    record_identity(&socket_identity(&std::fs::symlink_metadata(&temporary)?))?;
    before_publish();
    match std::fs::hard_link(&temporary, socket) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            anyhow::bail!("a {role} is already listening on {}", socket.display());
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "publishing {}: the filesystem may not support hard links to sockets; use a --state-dir or --socket on a local filesystem",
                    socket.display()
                )
            })
        }
    }
    Ok(listener)
}

/// Longest summed timeout chain of a compound source operation, plus grace.
const COMPOUND_CALL_DEADLINE: Duration = Duration::from_secs(100);

fn call_deadline(value: &serde_json::Value) -> Duration {
    // Owner HTTP calls have a deadline. MCP answer waits keep their requested
    // long-poll duration, plus transport grace, instead of being cut short.
    let grace = Duration::from_secs(30);
    let wait = if value["op"] == "agent" {
        &value["request"]
    } else {
        value
    };
    if wait["op"] == "wait_answer" {
        Duration::from_millis(wait["wait_ms"].as_u64().unwrap_or(0)).saturating_add(grace)
    } else if matches!(
        value["op"].as_str(),
        Some(
            "resolve_map_decision"
                | "preview_source"
                | "launch_source"
                | "register_map"
                | "refresh_map"
                | "register_artifact_map"
                | "preview_artifact_map"
        )
    ) {
        // These chain several source and observation-lock waits (up to about
        // 70 s with the hub's own per-step timeouts); cutting them off at 30 s
        // reports a false failure while the handler still commits.
        COMPOUND_CALL_DEADLINE
    } else {
        grace
    }
}

/// One-shot client used by the HTTP service.
pub async fn call<T: Serialize>(socket: &Path, req: &T) -> Result<serde_json::Value> {
    let value = serde_json::to_value(req)?;
    let mut line = serde_json::to_vec(&value)?;
    line.push(b'\n');
    if line.len() as u64 > MAX_LINE {
        return Ok(serde_json::to_value(oversized_line())?);
    }
    tokio::time::timeout(call_deadline(&value), async {
        let mut stream = UnixStream::connect(socket)
            .await
            .with_context(|| format!("hub daemon unreachable at {}", socket.display()))?;
        stream.write_all(&line).await?;
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).await?;
        anyhow::ensure!(
            reply.ends_with('\n'),
            "hub closed the connection before replying in full; the action may not have been applied"
        );
        serde_json::from_str(&reply).context("daemon sent invalid JSON")
    })
    .await
    .context("hub daemon response timed out; the request may still complete, so check its result before retrying")?
}

impl Hub {
    fn artifact_response(&self) -> Response {
        let (artifact_data, contexts, maps) = {
            let s = self.store.lock().unwrap();
            (
                s.data.artifact_data.clone(),
                s.artifact_map_contexts(),
                s.data.planning.maps.clone(),
            )
        };
        let mut map_associations = crate::artifacts::ArtifactMapAssociations::new();
        for context in contexts {
            // Use the same verified binding as source operations. A cached host label
            // cannot carry a map across a rebind, session change or checkout edit.
            let Ok(current) = self.source_binding(
                &context.host,
                context.checkout.clone(),
                context.path.clone(),
            ) else {
                continue;
            };
            if let Some(map) = maps.iter().find(|m| {
                m.project_id == context.project_id
                    && m.archive.is_none()
                    && m.unavailable.is_none()
                    && crate::planning::same_source_host(&m.source, &current)
                    && m.source.checkout == current.checkout
                    && m.source.herdr_session == current.herdr_session
                    && m.location_binding.as_deref() == Some(context.path.as_str())
                    && m.snapshot
                        .as_ref()
                        .is_some_and(|snapshot| snapshot.location == context.path)
            }) {
                map_associations
                    .entry(context.artifact_id)
                    .or_default()
                    .insert(context.project_id, map.id.clone());
            }
        }
        let mut artifact_data = artifact_data;
        for session in &mut artifact_data.markview.sessions {
            *session = session.public();
        }
        Response::Artifacts {
            ok: true,
            artifact_data,
            map_associations,
        }
    }
    fn markview_log_dir(&self) -> std::path::PathBuf {
        self.settings.lock().unwrap().state_dir.join("markview")
    }
    /// Open an owned Markview session for a local file artifact, reusing a
    /// verified live one. Every start re-verifies the source and its root.
    async fn open_markview(
        self: &Arc<Self>,
        artifact_id: &str,
        review: bool,
    ) -> Result<(crate::artifacts::MarkviewSession, bool)> {
        use crate::artifacts::{self as av, MarkviewKind};
        let kind = if review {
            MarkviewKind::Review
        } else {
            MarkviewKind::Serve
        };
        let (artifact, host, path) = {
            let store = self.store.lock().unwrap();
            let (host, path) = store.markview_source(artifact_id)?;
            let id = store
                .canonical_artifact_id(artifact_id)
                .context("unknown artifact")?;
            (id, host, path)
        };
        if host != crate::state::LOCAL_HOST {
            return self
                .open_remote_markview(artifact, host, path, review)
                .await;
        }
        // One open per artifact at a time: resolve, spawn and record stay serial.
        let _serial = markview_open_lock(&artifact).lock_owned().await;
        let guard = av::RootGuard::from_environment(&self.settings.lock().unwrap().state_dir);
        let target = tokio::task::spawn_blocking(move || av::markview_target(&host, &path, &guard))
            .await
            .context("source check failed")??;
        let bin = av::markview_binary();
        {
            let bin = bin.clone();
            tokio::task::spawn_blocking(move || av::markview_probe(&bin, review))
                .await
                .context("Markview probe failed")??;
        }
        let root = target.root.to_string_lossy().into_owned();
        let location = target.target.to_string_lossy().into_owned();
        // Reuse a verified session; stop any that no longer match this source.
        let existing: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .markview_sessions()
            .iter()
            .filter(|s| {
                s.running()
                    && s.artifact_id == artifact
                    && s.kind == kind
                    && s.host == crate::state::LOCAL_HOST
            })
            .cloned()
            .collect();
        for session in existing {
            let same = session.kind == kind
                && session.target == location
                && session.root == root
                && session.collection == target.collection;
            let checked = {
                let session = session.clone();
                tokio::task::spawn_blocking(move || {
                    (
                        av::check_markview_process(&session),
                        av::markview_port_open(session.port),
                    )
                })
                .await?
            };
            match checked {
                (av::ProcessCheck::Match, true) if same => {
                    self.store.lock().unwrap().markview_touch(&session.id)?;
                    let session = self
                        .store
                        .lock()
                        .unwrap()
                        .markview_session(&session.id)
                        .context("session ended")?;
                    return Ok((session, true));
                }
                (av::ProcessCheck::Match, _) => {
                    // Either the source changed or the listener is dead: replace it.
                    let stale = session.clone();
                    if let Err(e) =
                        tokio::task::spawn_blocking(move || av::stop_markview_process(&stale))
                            .await?
                    {
                        // Only a process that is not ours may be forgotten; otherwise keep the
                        // record and do not start a second server beside it.
                        if !e.record_may_end() {
                            anyhow::bail!("Could not stop the stale Markview session: {e}");
                        }
                    }
                    self.store.lock().unwrap().markview_end(
                        &session.id,
                        "source changed or listener lost",
                        None,
                    )?;
                }
                (av::ProcessCheck::Gone, _) => {
                    self.store
                        .lock()
                        .unwrap()
                        .markview_end(&session.id, "exited", None)?;
                }
                (av::ProcessCheck::Mismatch(why), _) => {
                    self.store
                        .lock()
                        .unwrap()
                        .markview_end(&session.id, &why, None)?;
                }
                (av::ProcessCheck::Unknown(why), _) => {
                    anyhow::bail!("Could not verify the existing Markview session: {why}. Try again in a moment.")
                }
            }
        }
        let comments = {
            let root = target.root.clone();
            tokio::task::spawn_blocking(move || av::prepare_comment_store(&root)).await?
        };
        if review {
            if let Some(why) = &comments.read_only {
                anyhow::bail!("Review needs to save comments, but {why}. Make the directory writable, or open it read-only instead.");
            }
        }
        let annotate = comments.read_only.is_none();
        let mut notice = comments
            .read_only
            .as_ref()
            .map(|why| format!("Read-only session: {why}."));
        if comments.created {
            self.store.lock().unwrap().markview_note_created(&root)?;
        }
        let created_before = self.store.lock().unwrap().markview_created_dir(&root);
        if comments.created || (created_before && annotate) {
            notice = Some(format!(
                "Comments are saved in {root}/.markview, which Drover created. Drover never deletes it."
            ));
        }
        let id = format!("mv_{}", crate::random_hex(6));
        let port = av::markview_free_port()?;
        let args = av::markview_args(kind, &target, annotate, port);
        let log_dir = self.markview_log_dir();
        let now = crate::state::now_ms();
        let mut session = av::MarkviewSession {
            id: id.clone(),
            artifact_id: artifact,
            kind,
            root,
            target: location,
            collection: target.collection,
            annotate,
            read_only: !annotate,
            notice,
            port,
            pid: 0,
            process: None,
            started_ms: now,
            last_used_ms: now,
            ended_ms: None,
            ended_reason: None,
            verdict: None,
            output: None,
            host: crate::state::LOCAL_HOST.into(),
            forward: None,
        };
        let (pid, child) = match kind {
            MarkviewKind::Serve => {
                let (bin, log_dir) = (bin.clone(), log_dir.clone());
                let pid =
                    tokio::task::spawn_blocking(move || av::start_serve(&bin, &log_dir, &args))
                        .await
                        .context("Markview start failed")??;
                (pid, None)
            }
            MarkviewKind::Review => {
                {
                    use std::os::unix::fs::DirBuilderExt;
                    std::fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(&log_dir)
                        .context("cannot create the Markview log directory")?;
                }
                let output = log_dir.join(format!("review-{id}.out"));
                let file = {
                    use std::os::unix::fs::OpenOptionsExt;
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .mode(0o600)
                        .open(&output)
                        .context("cannot create review output")?
                };
                let mut command = tokio::process::Command::new(&bin);
                command
                    .args(&args)
                    .current_dir(&log_dir)
                    .stdin(std::process::Stdio::null())
                    .stdout(file)
                    .stderr(std::process::Stdio::null())
                    .process_group(0);
                let child = command
                    .spawn()
                    .map_err(|e| anyhow::anyhow!("Markview did not start: {e}"))?;
                session.output = Some(output.to_string_lossy().into_owned());
                (
                    child.id().context("Markview exited immediately")?,
                    Some(child),
                )
            }
        };
        session.pid = pid;
        // The recorded start identity is what every later stop verifies; without it, fail.
        for attempt in 0..2 {
            session.process = crate::process_identity::ProcessIdentity::read(pid).ok();
            if session.process.is_some() {
                break;
            }
            if attempt == 0 {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
        if session.process.is_none() {
            av::kill_unfinished_start(pid);
            anyhow::bail!("Markview started, but Drover could not record its process identity, so it was stopped. Try again.");
        }
        let ready = tokio::task::spawn_blocking({
            let session = session.clone();
            move || {
                if !av::wait_for_port(session.port, Duration::from_secs(5)) {
                    return Err("not ready");
                }
                if !av::listener_is_loopback_only(session.port) {
                    return Err("not loopback");
                }
                match av::check_markview_process(&session) {
                    av::ProcessCheck::Match => Ok(()),
                    _ => Err("unverified"),
                }
            }
        })
        .await?;
        if let Err(problem) = ready {
            av::kill_unfinished_start(pid);
            if problem == "not loopback" {
                anyhow::bail!("Markview is reachable beyond this machine's loopback address, so Drover stopped it and handed out no link.");
            }
            if problem == "unverified" {
                anyhow::bail!("Markview started with a command line Drover could not verify against the expected flags, port and target, so it was stopped.");
            }
            let log = std::fs::read_to_string(av::markview_log_path(&log_dir, port))
                .or_else(|_| std::fs::read_to_string(session.output.clone().unwrap_or_default()))
                .unwrap_or_default();
            anyhow::bail!(
                "Markview started but did not answer on port {port}. {}",
                av::bounded_text(log.trim())
            );
        }
        self.store
            .lock()
            .unwrap()
            .markview_record(session.clone(), comments.created)?;
        if let Some(mut child) = child {
            let hub = self.clone();
            let (bin, id, target) = (bin, session.id.clone(), target.target.clone());
            let output = session.output.clone().unwrap_or_default();
            markview_waiters().lock().unwrap().insert(id.clone());
            tokio::spawn(async move {
                use std::os::unix::process::ExitStatusExt;
                // A signal is a negative code so it can never approve.
                let code = child
                    .wait()
                    .await
                    .ok()
                    .and_then(|s| s.code().or_else(|| s.signal().map(|n| -n)));
                let verdict = tokio::task::spawn_blocking(move || {
                    let stdout = std::fs::read_to_string(&output).unwrap_or_default();
                    av::review_verdict(&stdout, code, || av::markview_annotations(&bin, &target))
                })
                .await;
                if let Ok(verdict) = verdict {
                    let _ = hub.store.lock().unwrap().markview_end(
                        &id,
                        "review finished",
                        Some(verdict),
                    );
                }
                markview_waiters().lock().unwrap().remove(&id);
            });
        }
        Ok((session, false))
    }
    /// The owner declared (DROVER_BROWSER_ON_HUB=1) that their browser runs on the hub
    /// machine, so the hub starts the same-port forward itself. Hub reachability is never
    /// inferred as browser reachability: without this, Drover only shows the command.
    fn browser_on_hub() -> bool {
        matches!(
            std::env::var("DROVER_BROWSER_ON_HUB").ok().as_deref(),
            Some("1") | Some("true")
        )
    }
    fn remote_markview_error(host: &str, e: crate::herdr::HerdrError) -> anyhow::Error {
        match e.kind.as_str() {
            "host_unreachable" | "link_lost" => anyhow::anyhow!(
                "Host {host} is not reachable ({}), so Markview was not changed there. Restore the connection and try again.",
                e.message
            ),
            "spoke_unsupported" => anyhow::anyhow!(
                "{}. Upgrade Drover on host {host} to open Markview sessions there.",
                e.message
            ),
            _ => anyhow::anyhow!("{}", e.message),
        }
    }
    fn remote_link(&self, host: &str) -> Result<Arc<crate::host::Link>> {
        self.remotes
            .lock()
            .unwrap()
            .get(host)
            .cloned()
            .with_context(|| format!("Host {host} is not configured on this hub"))
    }
    /// Open an owned Markview session on a managed host through its spoke, then make it
    /// reachable from the owner's browser machine on the same port number.
    async fn open_remote_markview(
        self: &Arc<Self>,
        artifact: String,
        host: String,
        path: String,
        review: bool,
    ) -> Result<(crate::artifacts::MarkviewSession, bool)> {
        use crate::artifacts::{self as av, MarkviewKind};
        let kind = if review {
            MarkviewKind::Review
        } else {
            MarkviewKind::Serve
        };
        let link = self.remote_link(&host)?;
        anyhow::ensure!(
            link.is_connected(),
            "Host {host} is not connected, so Markview cannot start there. Restore the connection, then open it again."
        );
        let _serial = markview_open_lock(&artifact).lock_owned().await;
        let existing = self
            .store
            .lock()
            .unwrap()
            .markview_sessions()
            .iter()
            .find(|s| s.running() && s.artifact_id == artifact && s.kind == kind && s.host == host)
            .cloned();
        let on_hub = Self::browser_on_hub();
        let id = format!("mv_{}", crate::random_hex(6));
        let mut opened = None;
        for attempt in 0..5 {
            // The hub is the browser machine: pick a port free here, and let the spoke
            // refuse it if it is taken there. Otherwise the spoke picks one free on its host.
            let port = if on_hub {
                Some(av::markview_free_port()?)
            } else {
                None
            };
            match link
                .markview_open(&path, review, port, &id, existing.clone())
                .await
            {
                Ok(o) => {
                    opened = Some(o);
                    break;
                }
                Err(e) if e.kind == "port_in_use" && attempt < 4 => continue,
                Err(e) => return Err(Self::remote_markview_error(&host, e)),
            }
        }
        let opened = opened.context("no free port found for the same-port forward")?;
        let mut session = opened.session;
        let reused_id = existing.as_ref().map(|e| e.id.as_str());
        let expected_id = if opened.reused {
            reused_id
        } else {
            Some(id.as_str())
        };
        anyhow::ensure!(
            opened.reused == (reused_id == Some(session.id.as_str()))
                && Some(session.id.as_str()) == expected_id
                && session.kind == kind
                && av::spoke_session_sane(&session),
            "Host {host} returned a Markview session that does not match the request, so Drover ignored it."
        );
        // The old record goes only when the spoke confirms its process is stopped or gone,
        // and only after its own forward is stopped; otherwise it stays so a later stop can run.
        if let Some(old) = existing
            .as_ref()
            .filter(|_| !opened.reused && opened.old_ended)
        {
            match self.stop_session_forward(old).await {
                Ok(()) => {
                    self.store.lock().unwrap().markview_end(
                        &old.id,
                        "source changed or listener lost",
                        None,
                    )?;
                }
                Err(why) => eprintln!(
                    "Markview forward of replaced session {} was not stopped: {why}; its record is kept",
                    old.id
                ),
            }
        }
        if opened.reused {
            let mut store = self.store.lock().unwrap();
            store.markview_touch(&session.id)?;
            session = store
                .markview_session(&session.id)
                .context("session ended")?;
        } else {
            let now = crate::state::now_ms();
            session.host = host.clone();
            session.artifact_id = artifact.clone();
            session.started_ms = now;
            session.last_used_ms = now;
            session.forward = None;
            let created_before = self
                .store
                .lock()
                .unwrap()
                .markview_created_dir(&av::created_key(&host, &session.root));
            if !opened.created_dir && created_before && session.annotate {
                session.notice = Some(format!(
                    "Comments are saved in {}/.markview, which Drover created. Drover never deletes it.",
                    session.root
                ));
            }
            let recorded = self
                .store
                .lock()
                .unwrap()
                .markview_record(session.clone(), opened.created_dir);
            if let Err(e) = recorded {
                // Never leave a process on the source host that no record can stop.
                let _ = link.markview_stop(&session).await;
                return Err(e);
            }
        }
        // The session already has a record, so a forward problem is a warning on the card,
        // never a failed open; an old forward that could not be stopped keeps its record.
        let forward = match self.ensure_forward(&link, &session, on_hub).await {
            Ok(forward) => forward,
            Err(e) => {
                let mut kept = session.forward.clone().unwrap_or_else(|| {
                    av::forward_note("failed", &link.cfg.target, session.port, "")
                });
                kept.detail = av::bounded_text(&format!(
                    "The session is open on {host}, but its forward could not be set up: {e:#}. Open it again, or run the command below on your browser machine."
                ));
                kept
            }
        };
        self.store
            .lock()
            .unwrap()
            .markview_set_forward(&session.id, Some(forward.clone()))?;
        session.forward = Some(forward);
        Ok((session, opened.reused))
    }
    /// The same-port path from the owner's browser machine. When the hub is that machine
    /// it starts `ssh -L` and records its PID; otherwise it only describes the command.
    async fn ensure_forward(
        &self,
        link: &Arc<crate::host::Link>,
        session: &crate::artifacts::MarkviewSession,
        on_hub: bool,
    ) -> Result<crate::artifacts::MarkviewForward> {
        use crate::artifacts as av;
        let (target, port) = (link.cfg.target.clone(), session.port);
        if !on_hub {
            // A forward this hub started earlier must be stopped, through its recorded
            // identity and exact argv, before its record is replaced by a command note.
            if let Err(why) = self.stop_session_forward(session).await {
                anyhow::bail!("could not stop the earlier forward: {why}");
            }
            return Ok(av::forward_note(
                "command",
                &target,
                port,
                format!(
                    "Run this on the machine where your browser runs, then open http://127.0.0.1:{port}/. Use the same port number at both ends: a different local port loads a read-only page. Drover cannot tell whether that machine can reach {} from here."
                    , link.cfg.target
                ),
            ));
        }
        if let Some(previous) = session
            .forward
            .clone()
            .filter(|f| f.state == "running" && f.pid > 0)
        {
            let probe = previous.clone();
            let (check, open) = tokio::task::spawn_blocking(move || {
                (
                    av::check_forward_process(&probe),
                    av::markview_port_open(probe.port),
                )
            })
            .await?;
            if check == av::ProcessCheck::Match && open {
                return Ok(previous);
            }
            let stale = previous.clone();
            match tokio::task::spawn_blocking(move || av::stop_forward(&stale)).await? {
                Err(e) if !e.record_may_end() => {
                    anyhow::bail!("could not stop the stale forward: {e}")
                }
                _ => {}
            }
        }
        let ssh_bin = link.cfg.ssh_bin.clone();
        if ssh_bin.chars().any(char::is_whitespace) {
            return Ok(av::forward_note(
                "failed",
                &target,
                port,
                "The configured ssh program has whitespace in its path, so Drover cannot verify the forward it would start. Run the command below yourself.",
            ));
        }
        // Under the same-machine test fixture the source host's own listener shares this
        // loopback; no real deployment sets this.
        let ignore = std::env::var_os("DROVER_TEST_REMOTE_SHARES_LOOPBACK").map(|_| session.pid);
        if let Some(reason) =
            tokio::task::spawn_blocking(move || av::port_conflict(port, ignore)).await?
        {
            return Ok(av::forward_note("port_mismatch", &target, port, reason));
        }
        let args = av::forward_args(&target, port);
        let mut child = match tokio::process::Command::new(&ssh_bin)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                return Ok(av::forward_note(
                    "failed",
                    &target,
                    port,
                    format!("Could not run {ssh_bin}: {e}. Run the command below yourself."),
                ))
            }
        };
        let Some(pid) = child.id() else {
            return Ok(av::forward_note(
                "failed",
                &target,
                port,
                "ssh exited immediately.",
            ));
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        let mut problem = None;
        let mut listening: Option<std::time::Instant> = None;
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                problem = Some(if av::port_is_free(port) {
                    ("failed", format!("ssh exited ({status}) before the forward was ready. Check the host's SSH access, or run the command below yourself."))
                } else {
                    ("port_mismatch", format!("Read-only page: ssh could not take port {port} on this machine ({status}), so the browser cannot reach Markview on the same port number. Free the port and open it again."))
                });
                break;
            }
            // An open port alone proves nothing: ssh binds its listener only after it has
            // connected, and another program may already hold the port. The listener must
            // belong to the spawned PID. Where the platform cannot say (no lsof), the
            // pre-spawn check and a grace period are the only evidence; that residual
            // window is documented.
            if av::markview_port_open(port) {
                let settled = *listening.get_or_insert_with(std::time::Instant::now);
                let proof =
                    tokio::task::spawn_blocking(move || av::listener_proof(port, pid, ignore))
                        .await?;
                match proof {
                    av::Proof::Owned => break,
                    av::Proof::Foreign => {
                        av::kill_unfinished_start(pid);
                        problem = Some(("port_mismatch", format!("Read-only page: another program holds port {port} on this machine, so the browser cannot reach Markview through the forward on the same port number. Free the port and open it again.")));
                        break;
                    }
                    av::Proof::Unproven if settled.elapsed() >= Duration::from_millis(400) => break,
                    _ => {}
                }
            }
            if std::time::Instant::now() >= deadline {
                av::kill_unfinished_start(pid);
                problem = Some(("failed", format!("ssh did not open port {port} on this machine in time, so Drover stopped it. Run the command below yourself.")));
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if let Some((state, detail)) = problem {
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            return Ok(av::forward_note(state, &target, port, detail));
        }
        // Reap it whenever it exits; the recorded identity, not this handle, guards signals.
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        let mut forward = av::forward_note(
            "running",
            &target,
            port,
            format!("Drover started this forward from the hub machine; it stops with the session. It assumes your browser runs on the hub machine: open http://127.0.0.1:{port}/ there."),
        );
        forward.ssh_bin = ssh_bin;
        forward.args = args;
        forward.pid = pid;
        forward.process = crate::process_identity::ProcessIdentity::read(pid).ok();
        let verify = forward.clone();
        let verified = forward.process.is_some()
            && tokio::task::spawn_blocking(move || av::check_forward_process(&verify)).await?
                == av::ProcessCheck::Match;
        if !verified {
            av::kill_unfinished_start(pid);
            return Ok(av::forward_note(
                "failed",
                &target,
                port,
                "Drover could not verify the forward's process identity and command line, so it stopped it. Run the command below yourself.",
            ));
        }
        Ok(forward)
    }
    /// Stop the hub-started forward of a session, if it still verifies as Drover's own.
    async fn stop_session_forward(
        &self,
        session: &crate::artifacts::MarkviewSession,
    ) -> std::result::Result<(), String> {
        let Some(forward) = session.forward.clone().filter(|f| f.pid > 0) else {
            return Ok(());
        };
        match tokio::task::spawn_blocking(move || crate::artifacts::stop_forward(&forward)).await {
            Ok(Ok(_)) => Ok(()),
            // Alive but not ours: nothing was signaled and there is nothing left to own.
            Ok(Err(e)) if e.record_may_end() => Ok(()),
            Ok(Err(e)) => Err(e.to_string()),
            Err(e) => Err(e.to_string()),
        }
    }
    async fn stop_remote_markview(&self, session: crate::artifacts::MarkviewSession) -> Result<()> {
        let link = self.remote_link(&session.host)?;
        let outcome = link
            .markview_stop(&session)
            .await
            .map_err(|e| Self::remote_markview_error(&session.host, e))?;
        let reason = match outcome.as_str() {
            "stopped" => "stopped by owner",
            "gone" => "exited",
            _ => "process no longer verified",
        };
        // Keep the record if the forward cannot be verified, so a retry can still stop it.
        if let Err(why) = self.stop_session_forward(&session).await {
            anyhow::bail!("The session stopped, but its forward could not be verified: {why}; Drover did not signal it. Try again.");
        }
        self.store
            .lock()
            .unwrap()
            .markview_end(&session.id, reason, None)?;
        if outcome == "mismatch" {
            anyhow::bail!(
                "The process on {} is not the recorded Markview session; Drover did not signal it",
                session.host
            );
        }
        Ok(())
    }
    /// Remote sessions: the spoke verifies the process; the hub only ends records and forwards.
    async fn remote_markview_sweep(self: &Arc<Self>, session: crate::artifacts::MarkviewSession) {
        use crate::artifacts as av;
        let idle = std::env::var("DROVER_MARKVIEW_IDLE_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|s| s * 1000)
            .unwrap_or(av::MARKVIEW_IDLE_MS);
        let Ok(link) = self.remote_link(&session.host) else {
            return;
        };
        if !link.is_connected() {
            // Nothing can be verified or stopped now; keep the record for later.
            return;
        }
        let Ok(check) = link.markview_check(&session).await else {
            return;
        };
        let ended = match check.state.as_str() {
            "gone" | "mismatch" => {
                if self.stop_session_forward(&session).await.is_err() {
                    return;
                }
                let reason = if check.state == "gone" {
                    "exited".to_string()
                } else {
                    check.detail.clone()
                };
                self.store
                    .lock()
                    .unwrap()
                    .markview_end(&session.id, &reason, check.verdict)
            }
            // A review waiting for a person is never idle-stopped.
            "match"
                if session.kind == av::MarkviewKind::Serve
                    && crate::state::now_ms().saturating_sub(session.last_used_ms) >= idle =>
            {
                match link.markview_stop(&session).await {
                    Ok(_) => {}
                    Err(e) => {
                        eprintln!(
                            "Markview idle stop on {} will retry: {}",
                            session.host, e.message
                        );
                        return;
                    }
                }
                if let Err(why) = self.stop_session_forward(&session).await {
                    eprintln!("Markview forward stop will retry: {why}");
                    return;
                }
                self.store.lock().unwrap().markview_end(
                    &session.id,
                    "stopped after the idle timeout",
                    None,
                )
            }
            "match" => {
                self.note_lost_forward(&session, &link).await;
                return;
            }
            _ => return,
        };
        if let Err(e) = ended {
            eprintln!("Markview session bookkeeping failed: {e:#}");
        }
    }
    /// A hub-started forward that died, or no longer verifies as Drover's, is shown as
    /// failed with the command to run. It is never signaled or restarted silently.
    async fn note_lost_forward(
        &self,
        session: &crate::artifacts::MarkviewSession,
        link: &Arc<crate::host::Link>,
    ) {
        use crate::artifacts as av;
        let Some(forward) = session
            .forward
            .clone()
            .filter(|f| f.state == "running" && f.pid > 0)
        else {
            return;
        };
        let probe = forward.clone();
        let Ok(check) =
            tokio::task::spawn_blocking(move || av::check_forward_process(&probe)).await
        else {
            return;
        };
        if matches!(
            check,
            av::ProcessCheck::Match | av::ProcessCheck::Unknown(_)
        ) {
            return;
        }
        let note = av::forward_note(
            "failed",
            &link.cfg.target,
            forward.port,
            format!(
                "Forward lost: the ssh forward on port {} is no longer running, so the browser cannot reach Markview and the page is unreachable or read-only. Open it again to rebuild it, or run the command below on your browser machine.",
                forward.port
            ),
        );
        if let Err(e) = self
            .store
            .lock()
            .unwrap()
            .markview_set_forward(&session.id, Some(note))
        {
            eprintln!("Markview forward state could not be saved: {e:#}");
        }
    }
    async fn stop_markview(&self, session_id: &str) -> Result<()> {
        let session = self
            .store
            .lock()
            .unwrap()
            .markview_session(session_id)
            .context("unknown Markview session")?;
        if session.host != crate::state::LOCAL_HOST {
            return self.stop_remote_markview(session).await;
        }
        let stopping = session.clone();
        let outcome =
            tokio::task::spawn_blocking(move || crate::artifacts::stop_markview_process(&stopping))
                .await?;
        let reason = match &outcome {
            Ok(true) => "stopped by owner",
            Ok(false) => "exited",
            // Unverified or still running: keep the record so it can be stopped later.
            Err(e) if !e.record_may_end() => return Err(anyhow::anyhow!("{e}")),
            Err(_) => "process no longer verified",
        };
        self.store
            .lock()
            .unwrap()
            .markview_end(session_id, reason, None)?;
        outcome.map(|_| ()).map_err(|e| anyhow::anyhow!("{e}"))
    }
    /// End sessions whose process left, no longer verifies, or has been idle too long.
    async fn markview_sweep(self: &Arc<Self>) {
        use crate::artifacts as av;
        let idle = std::env::var("DROVER_MARKVIEW_IDLE_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|s| s * 1000)
            .unwrap_or(av::MARKVIEW_IDLE_MS);
        let sessions: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .markview_sessions()
            .iter()
            .filter(|s| s.running())
            .cloned()
            .collect();
        for session in sessions.iter().filter(|s| s.host != av::LOCAL_HOST) {
            self.remote_markview_sweep(session.clone()).await;
        }
        for session in sessions.into_iter().filter(|s| s.host == av::LOCAL_HOST) {
            let checked = {
                let session = session.clone();
                tokio::task::spawn_blocking(move || av::check_markview_process(&session)).await
            };
            let Ok(checked) = checked else { continue };
            let tracked = markview_waiters().lock().unwrap().contains(&session.id);
            let result = match checked {
                av::ProcessCheck::Gone if tracked => continue,
                av::ProcessCheck::Unknown(_) => continue,
                av::ProcessCheck::Gone => {
                    // A review that outlived the hub: its exit code is lost.
                    let verdict = if session.kind == av::MarkviewKind::Review {
                        let session = session.clone();
                        tokio::task::spawn_blocking(move || {
                            let stdout = session
                                .output
                                .as_deref()
                                .and_then(|p| std::fs::read_to_string(p).ok())
                                .unwrap_or_default();
                            av::review_verdict(&stdout, None, || {
                                av::markview_annotations(
                                    &av::markview_binary(),
                                    Path::new(&session.target),
                                )
                            })
                        })
                        .await
                        .ok()
                    } else {
                        None
                    };
                    self.store
                        .lock()
                        .unwrap()
                        .markview_end(&session.id, "exited", verdict)
                }
                av::ProcessCheck::Mismatch(why) => {
                    self.store
                        .lock()
                        .unwrap()
                        .markview_end(&session.id, &why, None)
                }
                // A review waiting for a person is never idle-stopped: stopping it would
                // discard the verdict. Ordinary sessions count from the last open or reuse.
                av::ProcessCheck::Match
                    if session.kind == av::MarkviewKind::Serve
                        && crate::state::now_ms().saturating_sub(session.last_used_ms) >= idle =>
                {
                    let stopping = session.clone();
                    let stopped =
                        tokio::task::spawn_blocking(move || av::stop_markview_process(&stopping))
                            .await;
                    match stopped {
                        Ok(Err(e)) if !e.record_may_end() => {
                            // Not verified or still alive: keep the record and retry next sweep.
                            eprintln!("Markview idle stop will retry: {e}");
                            continue;
                        }
                        Err(_) => continue,
                        _ => {}
                    }
                    self.store.lock().unwrap().markview_end(
                        &session.id,
                        "stopped after the idle timeout",
                        None,
                    )
                }
                av::ProcessCheck::Match => continue,
            };
            if let Err(e) = result {
                eprintln!("Markview session bookkeeping failed: {e:#}");
            }
        }
    }
    async fn prepare_artifact(
        &self,
        reference: crate::artifacts::ArtifactReference,
        group: Option<crate::artifacts::ArtifactGroup>,
    ) -> Result<crate::artifacts::PreparedArtifact> {
        let data = self.store.lock().unwrap().data.artifact_data.clone();
        crate::bounded_filesystem(Duration::from_secs(10), move || {
            crate::artifacts::PreparedArtifact::read(&data, reference, group)
        })
        .await
        .context("artifact filesystem preflight failed")?
    }
    fn source_binding(
        &self,
        host: &str,
        checkout: String,
        path: String,
    ) -> Result<crate::planning::MapSource> {
        self.ensure_host_connected(host, "source execution host is unavailable")?;
        let endpoint = self.herdr_for(host)?;
        let spoke_id = match &endpoint {
            Herdr::Local(_) => None,
            Herdr::Remote(l) => Some(
                l.pinned()
                    .context("source spoke has no verified identity")?,
            ),
        };
        Ok(crate::planning::MapSource {
            host: host.into(),
            checkout,
            path,
            spoke_id,
            herdr_session: endpoint.session(),
        })
    }
    async fn source_call(
        &self,
        source: &crate::planning::MapSource,
        operation: crate::planning::SourceOperation,
    ) -> Result<crate::planning::SourceReply, HerdrError> {
        self.herdr_for(&source.host)
            .map_err(HerdrError::from)?
            .source_operation(
                crate::host::RequestIdentity {
                    id: "planning-source",
                    spoke: source.spoke_id.as_deref(),
                    session: &source.herdr_session,
                    target: None,
                },
                operation,
            )
            .await
    }
    fn observation_lock<'a>(&'a self, id: &'a str) -> MapObservation<'a> {
        let gate = self
            .source_observations
            .lock()
            .unwrap()
            .entry(id.into())
            .or_default()
            .clone();
        MapObservation {
            locks: &self.source_observations,
            id,
            gate: Some(gate),
        }
    }
    async fn artifact_map_location(
        &self,
        artifact: &str,
        project: &str,
    ) -> Result<(String, String, String)> {
        let (host, path, checkout) = {
            let s = self.store.lock().unwrap();
            let id = s
                .canonical_artifact_id(artifact)
                .context("unknown artifact")?;
            let a = s
                .data
                .artifact_data
                .artifacts
                .iter()
                .find(|a| a.id == id)
                .unwrap();
            anyhow::ensure!(
                a.classification.effective() == crate::artifacts::ArtifactType::Map,
                "artifact is not classified as a map"
            );
            let crate::artifacts::ArtifactIdentity::File { host, path } = &a.identity else {
                anyhow::bail!("artifact file identity is not verified")
            };
            let checkout = s
                .data
                .projects
                .iter()
                .find(|p| p.id == project)
                .context("unknown project")?
                .checkouts
                .get(host)
                .context("configure project checkout on this host first")?
                .clone();
            (host.clone(), path.clone(), checkout)
        };
        let source = self.source_binding(&host, checkout.clone(), path.clone())?;
        let reply = self
            .source_call(
                &source,
                crate::planning::SourceOperation::LocateArtifact {
                    checkout: checkout.clone(),
                    path,
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        Ok((
            host,
            checkout,
            reply
                .artifact_path
                .context("source did not resolve an artifact path")?,
        ))
    }
    async fn register_artifact_map(
        &self,
        artifact: &str,
        project: &str,
        expected_checkout: &str,
        relative: &str,
    ) -> Result<crate::planning::TrackedMap> {
        let (resolved_host, resolved_checkout, resolved_path) =
            self.artifact_map_location(artifact, project).await?;
        anyhow::ensure!(
            resolved_checkout == expected_checkout && resolved_path == relative,
            "artifact or checkout changed; review registration again"
        );
        let (host, absolute, checkout, ws) = {
            let s = self.store.lock().unwrap();
            let id = s
                .canonical_artifact_id(artifact)
                .context("unknown artifact")?;
            let a = s
                .data
                .artifact_data
                .artifacts
                .iter()
                .find(|a| a.id == id)
                .unwrap();
            anyhow::ensure!(
                a.classification.effective() == crate::artifacts::ArtifactType::Map,
                "artifact is not classified as a map"
            );
            let crate::artifacts::ArtifactIdentity::File { host, path } = &a.identity else {
                anyhow::bail!("map file identity is unverified")
            };
            let checkout = s
                .data
                .projects
                .iter()
                .find(|p| p.id == project)
                .context("unknown project")?
                .checkouts
                .get(host)
                .context("configure project checkout on this host first")?
                .clone();
            anyhow::ensure!(
                checkout == expected_checkout,
                "checkout changed; review registration again"
            );
            crate::planning::relative(relative)?;
            anyhow::ensure!(
                host == &resolved_host,
                "artifact host changed; review registration again"
            );
            let attached = s.data.artifact_data.attachments.iter().any(|x| {
                x.artifact_id == id
                    && x.active
                    && x.scope
                        .attribution(&s.data)
                        .is_ok_and(|(p, _)| p == project)
            });
            anyhow::ensure!(attached, "artifact is not attached to this project");
            (
                host.clone(),
                path.clone(),
                checkout,
                s.data.planning.project_workstreams.get(project).cloned(),
            )
        };
        self.register_map_checked(
            None,
            project,
            &host,
            relative,
            ws.as_deref(),
            Some((&checkout, &absolute)),
        )
        .await
    }
    async fn register_map(
        &self,
        map_id: Option<String>,
        project: &str,
        host: &str,
        path: &str,
        ws: Option<&str>,
    ) -> Result<crate::planning::TrackedMap> {
        self.register_map_checked(map_id, project, host, path, ws, None)
            .await
    }
    async fn register_map_checked(
        &self,
        map_id: Option<String>,
        project: &str,
        host: &str,
        path: &str,
        ws: Option<&str>,
        expected: Option<(&str, &str)>,
    ) -> Result<crate::planning::TrackedMap> {
        let id = map_id.unwrap_or_else(|| format!("map_{}", crate::random_hex(6)));
        crate::planning::valid_id(&id)?;
        let observation = self.observation_lock(&id);
        let _observation = observation.lock().await;
        self.register_map_locked(id.clone(), project, host, path, ws, expected)
            .await
    }
    async fn register_map_locked(
        &self,
        id: String,
        project: &str,
        host: &str,
        path: &str,
        ws: Option<&str>,
        expected: Option<(&str, &str)>,
    ) -> Result<crate::planning::TrackedMap> {
        crate::planning::relative(path)?;
        let checkout = {
            let store = self.store.lock().unwrap();
            store.data.ensure_active_project(project)?;
            if let Some(ws) = ws {
                crate::planning::check_workstream(&store.data, project, ws)?;
            }
            store
                .data
                .projects
                .iter()
                .find(|p| p.id == project)
                .context("unknown project")?
                .checkouts
                .get(host)
                .context("configure the project checkout on the map host first")?
                .clone()
        };
        let source = self.source_binding(host, checkout, path.into())?;
        let observed = self
            .source_call(
                &source,
                crate::planning::SourceOperation::ReadMap {
                    checkout: source.checkout.clone(),
                    path: source.path.clone(),
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!(e.message))
            .and_then(|r| r.snapshot.context("source returned no map"));
        if let Some((checkout, path)) = expected {
            anyhow::ensure!(
                source.checkout == checkout,
                "checkout changed; review registration again"
            );
            anyhow::ensure!(
                observed.as_ref().is_ok_and(|s| s.location == path),
                "artifact source changed or is unavailable; registration refused"
            );
            if let Some(map) = self
                .store
                .lock()
                .unwrap()
                .data
                .planning
                .maps
                .iter()
                .find(|m| {
                    m.project_id == project
                        && m.archive.is_none()
                        && crate::planning::same_source_host(&m.source, &source)
                        && m.source.checkout == source.checkout
                        && m.location_binding.as_deref() == Some(path)
                })
            {
                return Ok(map.clone());
            }
        }
        self.store.lock().unwrap().planning_edit(|data| {
            // An observed canonical retarget is not an owner-selected location
            // update. Only a changed selector (or an initial, unpinned source)
            // can establish a different authority here; destination edits cannot.
            let accepts_location = data
                .planning
                .maps
                .iter()
                .find(|m| m.id == id)
                .is_none_or(|m| {
                    m.location_binding.is_none()
                        || m.source.host != source.host
                        || m.source.spoke_id != source.spoke_id
                        || m.source.checkout != source.checkout
                        || m.source.path != source.path
                });
            anyhow::ensure!(
                !data.planning.detached.contains_key(&id),
                "that map ID belongs to a detached registration; register the source again for a fresh map"
            );
            if let Some(existing) = data.planning.maps.iter().find(|m| m.id != id
                && crate::planning::same_source_host(&m.source, &source)
                && ((m.source.checkout == source.checkout && m.source.path == path)
                    || (accepts_location
                        && observed
                            .as_ref()
                            .ok()
                            .is_some_and(
                                |next| m.location_binding.as_ref() == Some(&next.location)
                            ))))
            {
                anyhow::ensure!(
                    existing.archive.is_none(),
                    "authoritative map source is already registered as an archived map ({}); Restore it instead of registering it again",
                    existing.id
                );
                anyhow::bail!("authoritative map source is already registered");
            }
            if let Some(m) = data.planning.maps.iter_mut().find(|m| m.id == id) {
                anyhow::ensure!(
                    m.archive.is_none(),
                    "map is archived; Restore it before changing its registration"
                );
                anyhow::ensure!(
                    m.project_id == project,
                    "a map cannot move to another project"
                );
                // Destination defaults and aliases resolving to the same canonical
                // source do not change decision authority. Dispatch independently
                // revalidates its effective workstream and source settings.
                let same_location = match (&m.snapshot, &observed) {
                    (Some(old), Ok(next)) => {
                        old.checkout == next.checkout && old.location == next.location
                    }
                    _ => m.source.checkout == source.checkout && m.source.path == source.path,
                };
                let authority_changed = accepts_location
                    && (m.source.host != source.host
                        || m.source.spoke_id != source.spoke_id
                        || !same_location);
                if authority_changed {
                    m.registration_revision = m
                        .registration_revision
                        .checked_add(1)
                        .context("map registration revision exhausted")?;
                }
                if accepts_location {
                    if let Ok(next) = &observed {
                        m.location_binding = Some(next.location.clone());
                    } else if authority_changed {
                        m.location_binding = None;
                    }
                }
                // An unavailable read during a destination-only edit cannot
                // unpin the original source or acknowledge a future alias retarget.
                m.source = source.clone();
                m.default_workstream_id = ws.map(str::to_owned);
                m.unavailable = Some("source registration changed; refreshing".into());
            } else {
                anyhow::ensure!(
                    data.planning.maps.len() < 64,
                    "at most 64 maps may be registered"
                );
                data.planning.maps.push(crate::planning::TrackedMap {
                    id: id.clone(),
                    project_id: project.into(),
                    source: source.clone(),
                    default_workstream_id: ws.map(str::to_owned),
                    snapshot: None,
                    unavailable: Some("source has not been verified".into()),
                    last_checked_ms: 0,
                    attention_since_ms: None,
                    source_problem_since_ms: None,
                    retired_numbers: Default::default(),
                    retired_tickets: Default::default(),
                    location_binding: observed.as_ref().ok().map(|s| s.location.clone()),
                    registration_revision: 1,
                    archive: None,
                });
            }
            Ok(())
        })?;
        self.store
            .lock()
            .unwrap()
            .observe_map(&id, &source, observed)
    }
    async fn run_source_sweep(self: Arc<Self>, sweep: SourceSweep, period: Duration) {
        let mut ticks = tokio::time::interval(period);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut active = HashSet::new();
        let mut hosts = HashMap::new();
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = ticks.tick() => {
                    for (host, ids) in self.source_sweep_work(sweep) {
                        if !active.insert(host.clone()) {
                            continue;
                        }
                        let hub = self.clone();
                        let task_host = host.clone();
                        let handle = tasks.spawn(async move {
                            for id in ids {
                                match sweep {
                                    SourceSweep::RefreshMaps => { let _ = hub.refresh_map(&id).await; }
                                    SourceSweep::ReleaseClaims => { hub.release_failed_source(&id).await; }
                                }
                            }
                            task_host
                        });
                        hosts.insert(handle.id(), host);
                    }
                }
                Some(result) = tasks.join_next_with_id() => {
                    settle_sweep_task(result, &mut hosts, &mut active);
                }
            }
        }
    }

    fn source_sweep_work(&self, sweep: SourceSweep) -> BTreeMap<String, Vec<String>> {
        if matches!(sweep, SourceSweep::ReleaseClaims) {
            self.recover_unstarted_sources();
        }
        let store = self.store.lock().unwrap();
        let mut hosts = BTreeMap::<String, Vec<String>>::new();
        match sweep {
            SourceSweep::RefreshMaps => {
                for map in store
                    .data
                    .planning
                    .maps
                    .iter()
                    .filter(|map| map.archive.is_none())
                {
                    hosts
                        .entry(map.source.host.clone())
                        .or_default()
                        .push(map.id.clone());
                }
            }
            SourceSweep::ReleaseClaims => {
                // Only a Map claim can be released; a Document run has nothing to retry.
                for run in store
                    .data
                    .runs
                    .iter()
                    .filter(|run| run.source_release_pending())
                    .filter(|run| !run_map_archived(&store.data, run))
                {
                    hosts
                        .entry(run.host.clone())
                        .or_default()
                        .push(run.id.clone());
                }
            }
        }
        hosts
    }
    /// Hub state only: the source is never read except by Restore's own refresh,
    /// whose failure leaves the map restored and marked unavailable.
    async fn apply_map_lifecycle(
        &self,
        id: &str,
        action: crate::planning::MapAction,
        registration_revision: u64,
    ) -> Result<Option<crate::planning::TrackedMap>> {
        self.require_map(id)?;
        // Wait out any refresh or claim write that is mid-flight for this map.
        let observation = self.observation_lock(id);
        let _observation = observation.lock().await;
        self.store
            .lock()
            .unwrap()
            .apply_map_lifecycle(id, action, registration_revision)?;
        let find = || self.store.lock().unwrap().data.planning.map(id).cloned();
        match action {
            crate::planning::MapAction::Detach => Ok(None),
            crate::planning::MapAction::Archive => find().map(Some),
            // Re-read the source to recompute the frontier. A failed read is
            // recorded on the map; it must not undo the restore.
            crate::planning::MapAction::Restore => self
                .refresh_map_locked(id)
                .await
                .or_else(|_| find())
                .map(Some),
        }
    }
    fn require_map(&self, id: &str) -> Result<()> {
        crate::planning::valid_id(id)?;
        self.store.lock().unwrap().data.planning.map(id)?;
        Ok(())
    }
    async fn refresh_map(&self, id: &str) -> Result<crate::planning::TrackedMap> {
        self.require_map(id)?;
        let observation = self.observation_lock(id);
        let _observation = observation.lock().await;
        self.refresh_map_locked(id).await
    }
    fn admit_local_map_read(&self, map_id: &str) -> Result<LocalMapRead> {
        const MAX_LOCAL_MAP_READS: usize = 16;
        let mut active = self.local_map_reads.lock().unwrap();
        anyhow::ensure!(
            !active.contains(map_id),
            "previous map read is still in progress"
        );
        anyhow::ensure!(
            active.len() < MAX_LOCAL_MAP_READS,
            "local map read capacity is exhausted"
        );
        active.insert(map_id.to_owned());
        Ok(LocalMapRead {
            active: self.local_map_reads.clone(),
            map_id: map_id.to_owned(),
        })
    }

    async fn refresh_map_locked(&self, id: &str) -> Result<crate::planning::TrackedMap> {
        let (map, current_checkout) = {
            let s = self.store.lock().unwrap();
            let map = s.data.planning.map(id)?.clone();
            anyhow::ensure!(
                map.archive.is_none(),
                "map is archived; Restore it to refresh"
            );
            let checkout = s
                .data
                .projects
                .iter()
                .find(|p| p.id == map.project_id)
                .and_then(|p| p.checkouts.get(&map.source.host))
                .cloned();
            (map, checkout)
        };
        let result = if map.source.host != LOCAL_HOST
            && self
                .remotes
                .lock()
                .unwrap()
                .get(&map.source.host)
                .is_none_or(|link| !link.is_connected())
        {
            Err(anyhow::anyhow!(
                "source execution host is unavailable; waiting for the host monitor"
            ))
        } else if current_checkout.as_ref() != Some(&map.source.checkout) {
            Err(anyhow::anyhow!(
                "project checkout changed; update the map registration explicitly"
            ))
        } else {
            let operation = crate::planning::SourceOperation::ReadMap {
                checkout: map.source.checkout.clone(),
                path: map.source.path.clone(),
            };
            let observed = if map.source.host == LOCAL_HOST {
                self.herdr_for(LOCAL_HOST)?;
                match self.admit_local_map_read(id) {
                    // The explicit refusal stays an error for the caller.
                    Err(e) if e.to_string().contains("still in progress") => return Err(e),
                    // Capacity exhaustion leaves the map unreadable, so record it.
                    Err(e) => Err(e),
                    Ok(admission) => {
                        let worker = tokio::task::spawn_blocking(move || {
                            // The read can outlive its caller's deadline on a stalled mount.
                            let _admission = admission;
                            crate::planning::execute_sync(operation)
                        });
                        match tokio::time::timeout(crate::host::SOURCE_TIMEOUT, worker).await {
                            Ok(Ok(reply)) => reply,
                            Ok(Err(e)) => Err(anyhow::anyhow!("map read worker failed: {e}")),
                            Err(_) => Err(anyhow::anyhow!(
                                "source operation timed out; its outcome is uncertain"
                            )),
                        }
                    }
                }
            } else {
                self.source_call(&map.source, operation)
                    .await
                    .map_err(|e| anyhow::anyhow!(e.message))
            };
            observed.and_then(|reply| reply.snapshot.context("source returned no map"))
        };
        self.store
            .lock()
            .unwrap()
            .observe_map(id, &map.source, result)
    }
    async fn prepare_map_decision(
        &self,
        id: &str,
        ticket: u32,
        authority: crate::planning::DecisionAuthority,
        revision: String,
        request_id: &str,
        answer: &str,
    ) -> Result<crate::planning::DecisionStatus> {
        self.require_map(id)?;
        crate::planning::valid_id(request_id)?;
        anyhow::ensure!(
            !answer.trim().is_empty() && answer.chars().count() <= crate::state::MAX_TEXT,
            "decision answer must contain 1 to {} characters",
            crate::state::MAX_TEXT
        );
        let lock = self.observation_lock(id);
        let _guard = lock.lock().await;
        let map = self.refresh_map_locked(id).await?;
        authority.validate(&map)?;
        let record = crate::planning::DecisionRecord::new(id, ticket, authority, revision, answer);
        self.store
            .lock()
            .unwrap()
            .prepare_decision(request_id, record)?;
        self.map_decision_status_locked(id, ticket, request_id)
            .await
    }
    async fn map_decision_status(
        &self,
        id: &str,
        ticket: u32,
        request_id: &str,
    ) -> Result<crate::planning::DecisionStatus> {
        self.require_map(id)?;
        crate::planning::valid_id(request_id)?;
        let lock = self.observation_lock(id);
        let _guard = lock.lock().await;
        self.refresh_map_locked(id).await?;
        self.map_decision_status_locked(id, ticket, request_id)
            .await
    }
    async fn map_decision_status_locked(
        &self,
        id: &str,
        ticket: u32,
        request_id: &str,
    ) -> Result<crate::planning::DecisionStatus> {
        use crate::planning::{
            DecisionMarkers as Markers, DecisionPhase as Phase, DecisionReadOutcome as Outcome,
            DecisionStatus,
        };
        let (map, record, active) = {
            let store = self.store.lock().unwrap();
            let map = store.data.planning.map(id)?.clone();
            let active = store.data.ensure_active_project(&map.project_id).is_ok();
            (
                map,
                store.data.planning.decisions.get(request_id).cloned(),
                active,
            )
        };
        let Some(mut record) = record else {
            return Ok(DecisionStatus{request_id:request_id.into(),record:None,outcome:Outcome::Uncertain{error:"No authoritative receipt exists for this saved request. Inspect the original tracker; the request will not be repeated".into()},retry_allowed:false});
        };
        anyhow::ensure!(
            record.map_id == id && record.ticket == ticket,
            "decision request belongs to another map or ticket"
        );
        let mut retry_allowed = false;
        let outcome = match record.phase {
            Phase::Committed => Outcome::Confirmed,
            Phase::Refused => Outcome::Refused,
            _ => {
                if record.authority.validate(&map).is_err() {
                    Outcome::Uncertain{error:"The original decision authority changed. Inspect its original source; nothing will be resent".into()}
                } else {
                    let mut source = map.source.clone();
                    source.checkout = record.authority.checkout.clone();
                    source.path = Path::new(&record.authority.location)
                        .strip_prefix(&record.authority.checkout)?
                        .to_str()
                        .context("source path is not UTF-8")?
                        .into();
                    let reply = self
                        .source_call(
                            &source,
                            crate::planning::SourceOperation::InspectDecision {
                                checkout: source.checkout.clone(),
                                path: source.path.clone(),
                                location: record.authority.location.clone(),
                                ticket,
                                request_id: request_id.into(),
                                answer_hash: record.answer_hash.clone(),
                                legacy_hash: record.legacy_hash.clone(),
                            },
                        )
                        .await;
                    match reply {
                        Err(error) => Outcome::Uncertain {
                            error: error.message,
                        },
                        Ok(reply) => match reply
                            .decision
                            .context("source returned no decision inspection")?
                        {
                            Markers::Committed => {
                                self.store
                                    .lock()
                                    .unwrap()
                                    .observe_decision(request_id, Phase::Committed)?;
                                record.phase = Phase::Committed;
                                Outcome::Confirmed
                            }
                            Markers::Refused => {
                                self.store
                                    .lock()
                                    .unwrap()
                                    .observe_decision(request_id, Phase::Refused)?;
                                record.phase = Phase::Refused;
                                Outcome::Refused
                            }
                            Markers::Absent if record.phase == Phase::Prepared => {
                                let snapshot = reply.snapshot.context("source returned no map")?;
                                let held = crate::planning::held_run_tokens(
                                    &self.store.lock().unwrap().data.runs,
                                    id,
                                );
                                retry_allowed = active
                                    && map.unavailable.is_none()
                                    && !map.retired_numbers.contains(&ticket)
                                    && snapshot.revision == record.revision
                                    && snapshot.tickets.iter().any(|row| {
                                        row.number == ticket
                                            && (row.frontier()
                                                || (row.owner_decision
                                                    && row.status == "claimed"
                                                    && row.reason.as_deref() == Some("claimed")
                                                    && row
                                                        .claim
                                                        .as_ref()
                                                        .is_some_and(|c| held.contains(c))))
                                    });
                                Outcome::NotSent
                            }
                            marker => {
                                if marker == Markers::Partial && record.phase == Phase::Prepared {
                                    self.store
                                        .lock()
                                        .unwrap()
                                        .observe_decision(request_id, Phase::Uncertain)?;
                                    record.phase = Phase::Uncertain;
                                }
                                Outcome::Uncertain{error:"The decision is partial or its admitted write is unconfirmed. Inspect the ticket and map; checking never completes or repeats source writes".into()}
                            }
                        },
                    }
                }
            }
        };
        Ok(DecisionStatus {
            request_id: request_id.into(),
            record: Some(record),
            outcome,
            retry_allowed,
        })
    }
    async fn resolve_map_decision(
        &self,
        id: &str,
        ticket: u32,
        authority: crate::planning::DecisionAuthority,
        revision: String,
        request_id: String,
        answer: String,
    ) -> Result<crate::planning::TrackedMap> {
        use crate::planning::{DecisionPhase as Phase, DecisionReadOutcome as Outcome};
        self.require_map(id)?;
        let observation = self.observation_lock(id);
        let _observation = observation.lock().await;
        let map = self.refresh_map_locked(id).await?;
        authority.validate(&map)?;
        anyhow::ensure!(map.unavailable.is_none(), "map source is unavailable");
        let record = crate::planning::DecisionRecord::new(
            id,
            ticket,
            authority.clone(),
            revision.clone(),
            &answer,
        );
        let admitted = self
            .store
            .lock()
            .unwrap()
            .admit_decision(&request_id, record)?;
        if !admitted {
            let status = self
                .map_decision_status_locked(id, ticket, &request_id)
                .await?;
            return match status.outcome {
                Outcome::Confirmed=>Ok(map),
                Outcome::Refused=>Err(crate::planning::DecisionRefused("decision was refused without source writes; review a fresh answer".into()).into()),
                _=>Err(anyhow::anyhow!("Decision outcome is uncertain. Inspect its source; the admitted write will not be repeated")),
            };
        }
        let mut canonical_source = map.source.clone();
        canonical_source.checkout = authority.checkout.clone();
        canonical_source.path = Path::new(&authority.location)
            .strip_prefix(&authority.checkout)?
            .to_str()
            .context("source path is not UTF-8")?
            .into();
        // Only a claim tied to a linked run of this map may be resolved over.
        let held_claim = {
            let store = self.store.lock().unwrap();
            let held = crate::planning::held_run_tokens(&store.data.runs, id);
            store
                .data
                .planning
                .maps
                .iter()
                .find(|m| m.id == id)
                .and_then(|m| m.snapshot.as_ref())
                .and_then(|s| s.tickets.iter().find(|t| t.number == ticket))
                .and_then(|t| t.claim.clone())
                .filter(|c| held.contains(c))
        };
        let result = self
            .source_call(
                &canonical_source,
                crate::planning::SourceOperation::Resolve {
                    location: authority.location,
                    checkout: canonical_source.checkout.clone(),
                    path: canonical_source.path.clone(),
                    ticket,
                    revision,
                    request_id: request_id.clone(),
                    answer,
                    held_claim,
                },
            )
            .await;
        let phase = match &result {
            Ok(_) => Phase::Committed,
            Err(error) if error.kind == "decision_refused" => Phase::Refused,
            _ => Phase::Uncertain,
        };
        self.store
            .lock()
            .unwrap()
            .observe_decision(&request_id, phase)?;
        let result = result.map_err(|error| {
            if error.kind == "decision_refused" {
                anyhow::Error::new(crate::planning::DecisionRefused(error.message))
            } else {
                anyhow::anyhow!(error.message)
            }
        })?;
        self.store.lock().unwrap().observe_map(
            id,
            &map.source,
            result.snapshot.context("source returned no map"),
        )
    }
    async fn wayfinder_preview(
        &self,
        map: &str,
        ticket: u32,
    ) -> Result<crate::planning::SourcePreview> {
        let map_id = crate::planning::resolve_command_map(&self.store.lock().unwrap().data, map)?;
        let request = crate::planning::SourceRequest::Map { map_id, ticket };
        self.source_preview(&request, &crate::planning::SourceOptions::default())
            .await
    }
    async fn source_preview(
        &self,
        request: &crate::planning::SourceRequest,
        options: &crate::planning::SourceOptions,
    ) -> Result<crate::planning::SourcePreview> {
        if let crate::planning::SourceRequest::Map { map_id, .. } = request {
            self.refresh_map(map_id).await?;
        }
        let preview = crate::planning::preview_settings(
            &self.store.lock().unwrap().data,
            request,
            options,
            &self.herdr.session,
        )?;
        self.verify_workflow_host(&preview.settings).await?;
        if let crate::planning::RunSource::Document { reference, .. } = &preview.source {
            let binding =
                self.source_binding(&preview.settings.host, String::new(), String::new())?;
            anyhow::ensure!(
                binding.spoke_id == preview.execution_spoke_id
                    && preview
                        .execution_session
                        .as_ref()
                        .is_none_or(|s| s == &binding.herdr_session),
                "execution host changed while preparing the document"
            );
            self.source_call(
                &binding,
                crate::planning::SourceOperation::CheckDocument {
                    reference: reference.clone(),
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        }
        Ok(preview)
    }
    /// One ordinary single-ticket preview per row; nothing is claimed. A row that
    /// cannot be dispatched carries its reason instead of failing the batch.
    async fn source_batch_preview(
        &self,
        map_id: &str,
        tickets: Vec<crate::planning::BatchTicket>,
        options: crate::planning::SourceOptions,
    ) -> Result<crate::planning::BatchPreview> {
        let tickets = crate::planning::normalize_batch(tickets)?;
        self.refresh_map(map_id).await?;
        let mut rows = Vec::new();
        for t in tickets {
            let request = crate::planning::SourceRequest::Map {
                map_id: map_id.into(),
                ticket: t.ticket,
            };
            let row_options = crate::planning::SourceOptions {
                prompt: t.prompt.clone(),
                ..options.clone()
            };
            let derived = self.derive_batch_row(&request, &row_options).await;
            rows.push(match derived {
                Ok((preview, digest)) => crate::planning::BatchRow {
                    ticket: t.ticket,
                    preview: Some(preview),
                    ticket_digest: Some(digest),
                    error: None,
                },
                Err(e) => crate::planning::BatchRow {
                    ticket: t.ticket,
                    preview: None,
                    ticket_digest: None,
                    error: Some(e.to_string()),
                },
            });
        }
        let mut hosts = crate::planning::host_loads(&self.store.lock().unwrap().data);
        for row in &rows {
            if let Some(p) = &row.preview {
                hosts.entry(p.settings.host.clone()).or_default();
            }
        }
        Ok(crate::planning::BatchPreview { rows, hosts })
    }
    /// Re-derives one row just before it launches. Only its own ticket digest,
    /// eligibility and effective settings must match; sibling changes are tolerated.
    async fn rederive_batch_row(
        &self,
        expected: &crate::planning::SourcePreview,
        ticket_digest: &str,
    ) -> Result<crate::planning::SourcePreview> {
        let changed = |why: String| anyhow::anyhow!("changed since preview: {why}");
        anyhow::ensure!(
            matches!(expected.request, crate::planning::SourceRequest::Map { .. }),
            "batch rows are map tickets"
        );
        if let crate::planning::SourceRequest::Map { map_id, .. } = &expected.request {
            self.refresh_map(map_id)
                .await
                .map_err(|e| changed(e.to_string()))?;
        }
        let (fresh, digest) = self
            .derive_batch_row(&expected.request, &expected.options)
            .await
            .map_err(|e| changed(e.to_string()))?;
        anyhow::ensure!(
            digest == ticket_digest && crate::planning::same_row(expected, &fresh),
            "changed since preview: the ticket or its launch settings changed"
        );
        Ok(fresh)
    }
    /// A row's preview and its ticket digest from one store snapshot, then the
    /// ordinary host verification. Does not refresh the map.
    async fn derive_batch_row(
        &self,
        request: &crate::planning::SourceRequest,
        options: &crate::planning::SourceOptions,
    ) -> Result<(crate::planning::SourcePreview, String)> {
        let (preview, digest) = {
            let store = self.store.lock().unwrap();
            (
                crate::planning::preview_settings(
                    &store.data,
                    request,
                    options,
                    &self.herdr.session,
                )?,
                crate::planning::ticket_digest(&store.data, request)?,
            )
        };
        self.verify_workflow_host(&preview.settings).await?;
        Ok((preview, digest))
    }
    fn source_launch_lock(&self, host: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.source_launches
            .lock()
            .unwrap()
            .entry(host.into())
            .or_default()
            .clone()
    }
    fn recover_unstarted_sources(&self) {
        let candidates: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .filter(|r| {
                matches!(r.status, RunStatus::Launching | RunStatus::Unknown)
                    && matches!(
                        r.source_stage,
                        Some(
                            crate::planning::SourceStage::Preparing
                                | crate::planning::SourceStage::Claimed
                        )
                    )
            })
            .map(|r| (r.id.clone(), r.host.clone()))
            .collect();
        let hosts: HashSet<_> = candidates.iter().map(|(_, host)| host.clone()).collect();
        for host in hosts {
            let lock = self.source_launch_lock(&host);
            let Ok(_idle) = lock.try_lock() else {
                continue;
            };
            for (id, _) in candidates
                .iter()
                .filter(|(_, candidate)| candidate == &host)
            {
                self.set(id, |r| {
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
                            "Source launch stopped before the Herdr attempt; nothing started"
                                .into();
                    }
                });
            }
        }
    }
    fn accepted_source_launch(
        &self,
        request_id: &str,
        expected: &crate::planning::SourcePreview,
    ) -> Result<Option<Run>> {
        let run = self
            .store
            .lock()
            .unwrap()
            .source_request(request_id)
            .cloned();
        if let Some(run) = &run {
            anyhow::ensure!(
                run.source_preview.as_ref() == Some(expected),
                "request ID belongs to another launch"
            );
        }
        Ok(run)
    }
    async fn launch_source(
        self: &Arc<Self>,
        request_id: &str,
        expected: &crate::planning::SourcePreview,
    ) -> Result<Run> {
        crate::planning::valid_id(request_id)?;
        // An accepted receipt is independent of today's endpoint, source or
        // authentication context. It never admits another launch or prompt.
        if let Some(run) = self.accepted_source_launch(request_id, expected)? {
            return Ok(run);
        }
        // Serialize revalidation and claim only against this execution host.
        // Recovery uses the same host gate; other hosts remain independent.
        // Only the host must be known here: an accepted request ID replays its
        // recorded run even if the host's Herdr target is unverified now. The
        // strict target check guards the new-launch path below.
        anyhow::ensure!(
            expected.settings.host == LOCAL_HOST
                || self
                    .remotes
                    .lock()
                    .unwrap()
                    .contains_key(&expected.settings.host),
            "unknown host {}",
            expected.settings.host
        );
        let launch = self.source_launch_lock(&expected.settings.host);
        let _launch = launch.lock().await;
        // Another request may have accepted this ID while the host gate waited.
        if let Some(run) = self.accepted_source_launch(request_id, expected)? {
            return Ok(run);
        }
        // A new execution must retain its previewed selector and a verified target.
        anyhow::ensure!(
            expected.execution_session.as_deref()
                == Some(self.herdr_for(&expected.settings.host)?.session().as_str()),
            "execution session changed after preview"
        );
        anyhow::ensure!(
            self.source_preview(&expected.request, &expected.options)
                .await?
                == *expected,
            "source or launch settings changed; preview again"
        );
        self.take_authentication_admission(&format!("source:{request_id}"), &expected.settings)?;
        let endpoint = self.herdr_for(&expected.settings.host)?;
        let session = endpoint.session();
        let (run, created) = self
            .store
            .lock()
            .unwrap()
            .create_preflighted_source_run(request_id, expected, &session)?;
        if !created {
            return Ok(run);
        }
        if let crate::planning::RunSource::Map {
            map_id,
            ticket,
            revision,
            source,
            registration,
            ..
        } = &expected.source
        {
            let observation = self.observation_lock(map_id);
            let observation_guard = observation.lock().await;
            let result = self
                .source_call(
                    source,
                    crate::planning::SourceOperation::Claim {
                        checkout: source.checkout.clone(),
                        path: source.path.clone(),
                        ticket: *ticket,
                        revision: revision.clone(),
                        token: request_id.into(),
                    },
                )
                .await;
            match result {
                Ok(reply) => {
                    // A failed hub save cannot authorize a process launch; keep the claim for reconciliation.
                    let observed = self.store.lock().unwrap().observe_map(
                        map_id,
                        registration,
                        reply.snapshot.context("claim returned no map"),
                    );
                    if let Err(e) = observed {
                        self.set(&run.id, |r| {
                            r.status = RunStatus::Failed;
                            r.detail = format!("Ticket claimed; no Herdr launch attempted: {e}");
                        });
                        return self.recorded_run(&run.id);
                    }
                    let claimed = self.store.lock().unwrap().update_run(&run.id, |r| {
                        r.source_stage = Some(crate::planning::SourceStage::Claimed)
                    });
                    if let Err(error) = claimed {
                        drop(observation_guard);
                        return self.fail_before_source_launch(&run.id, error).await;
                    }
                }
                Err(e) => {
                    let uncertain =
                        matches!(e.kind.as_str(), "link_lost" | "timeout" | "ambiguous");
                    self.set(&run.id, |r| {
                        // Regardless of the claim reply, no Herdr attempt occurred.
                        // Preparing persists the proof needed for safe compensation.
                        r.status = RunStatus::Failed;
                        r.detail = format!(
                            "Ticket claim {}: {}",
                            if uncertain {
                                "outcome unknown; nothing launched; reconciling own claim"
                            } else {
                                "refused; nothing launched"
                            },
                            e.message
                        );
                    });
                    return self.recorded_run(&run.id);
                }
            }
        }
        // Persist the attempt boundary before any Herdr operation. A crash after
        // this point is uncertain, while an earlier crash is a definite non-launch.
        let starting = self.store.lock().unwrap().update_run(&run.id, |r| {
            r.source_stage = Some(crate::planning::SourceStage::Starting);
            r.detail = "Source confirmed; creating a Herdr tab".into();
        });
        let run = match starting {
            Ok(run) => run,
            Err(error) => return self.fail_before_source_launch(&run.id, error).await,
        };
        self.spawn_recorded(run.clone());
        Ok(run)
    }
    async fn fail_before_source_launch(&self, run_id: &str, error: anyhow::Error) -> Result<Run> {
        self.set(run_id, |run| {
            run.status = RunStatus::Failed;
            run.source_stage = Some(crate::planning::SourceStage::Preparing);
            run.no_herdr_launch_attempt = true;
            run.detail = format!("No Herdr attempt; nothing started: {error}");
        });
        self.release_failed_source(run_id).await;
        self.recorded_run(run_id)
    }

    async fn release_failed_source(&self, run_id: &str) -> ReleaseOutcome {
        let Ok(run) = self.recorded_run(run_id) else {
            return ReleaseOutcome::NotApplicable;
        };
        if run.status != RunStatus::Failed
            || run.source_stage == Some(crate::planning::SourceStage::Released)
        {
            return ReleaseOutcome::NotApplicable;
        }
        let (Some(token), Some(preview)) = (&run.source_request_id, &run.source_preview) else {
            return ReleaseOutcome::NotApplicable;
        };
        if let crate::planning::RunSource::Map {
            map_id,
            ticket,
            source,
            registration,
            ..
        } = &preview.source
        {
            if run.claim_abandoned {
                return ReleaseOutcome::NotApplicable;
            }
            let observation = self.observation_lock(map_id);
            let _observation = observation.lock().await;
            // Checked under the lock Archive takes, so a release never writes a frozen source.
            if run_map_archived(&self.store.lock().unwrap().data, &run) {
                return ReleaseOutcome::Retained {
                    message: "map is archived; Restore it to release this claim".into(),
                    permanent: false,
                };
            }
            match self
                .source_call(
                    source,
                    crate::planning::SourceOperation::Release {
                        checkout: source.checkout.clone(),
                        path: source.path.clone(),
                        ticket: *ticket,
                        token: token.clone(),
                    },
                )
                .await
            {
                Ok(reply) => {
                    let _ = self.store.lock().unwrap().observe_map(
                        map_id,
                        registration,
                        reply.snapshot.context("release returned no map"),
                    );
                    let _ = self.store.lock().unwrap().update_run(run_id, |r| {
                        r.no_herdr_launch_attempt =
                            r.proven_never_started() && !r.start_refused_before_input;
                        r.source_stage = Some(crate::planning::SourceStage::Released);
                        // A diagnostic from an earlier failed release is stale now.
                        r.detail = without_release_diagnostic(&r.detail);
                    });
                    return ReleaseOutcome::Released;
                }
                Err(e) => {
                    let original = without_release_diagnostic(&run.detail);
                    let detail = format!("{original}{RELEASE_DIAGNOSTIC}{}", e.message);
                    if detail != run.detail {
                        self.set(run_id, |r| r.detail = detail);
                    }
                    return ReleaseOutcome::Retained {
                        message: e.message.clone(),
                        permanent: release_error_is_permanent(&e),
                    };
                }
            }
        }
        ReleaseOutcome::NotApplicable
    }
}

const RELEASE_DIAGNOSTIC: &str = " Ticket claim retained because release could not be confirmed: ";

/// Drop a stale "claim retained" diagnostic (and the reconciling wording that
/// precedes the first release attempt) once a release has succeeded.
fn without_release_diagnostic(detail: &str) -> String {
    let base = detail
        .split_once(RELEASE_DIAGNOSTIC)
        .map_or(detail, |(s, _)| s);
    base.replace(
        "outcome unknown; nothing launched; reconciling own claim",
        "outcome unknown; nothing launched",
    )
}

/// Account for one finished sweep task. A panicking host task is logged and
/// its host freed for the next tick; it must not end the sweeper and abort
/// every other host's tasks.
fn settle_sweep_task(
    result: Result<(tokio::task::Id, String), tokio::task::JoinError>,
    hosts: &mut HashMap<tokio::task::Id, String>,
    active: &mut HashSet<String>,
) {
    match result {
        Ok((id, host)) => {
            hosts.remove(&id);
            active.remove(&host);
        }
        Err(error) => {
            let host = hosts.remove(&error.id());
            eprintln!(
                "source sweep task for {} failed: {error}",
                host.as_deref().unwrap_or("an unknown host")
            );
            if let Some(host) = host {
                active.remove(&host);
            }
        }
    }
}

/// What a failed-claim release attempt established.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReleaseOutcome {
    /// Not a failed Map run, already released, or the claim was abandoned.
    NotApplicable,
    Released,
    /// The claim is still held. `permanent` errors cannot succeed on retry.
    Retained {
        message: String,
        permanent: bool,
    },
}

/// A release that can never succeed: the run's spoke was replaced, the host is
/// gone from this hub's configuration, or the checkout or map no longer exists.
/// Everything else (link loss, timeouts, a busy source) is retried.
fn release_error_is_permanent(error: &HerdrError) -> bool {
    error.kind == "identity_mismatch"
        || error.message.starts_with("unknown host")
        || error.message.contains("project checkout is unavailable")
        || error.message.contains("project checkout unavailable")
        || error.message.contains("map source is unavailable")
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_tab_label_is_the_friendly_name_then_the_run_id_and_stays_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "codex", "/tmp", "demo").unwrap();
        // Generated when the owner gave none, as the UI shows it.
        assert_eq!(
            super::launch_tab_label(&run),
            format!("{} [{}]", run.display_name(), run.id)
        );
        assert!(super::launch_tab_label(&run).starts_with("Agent 1 ["));
        let named = |name: &str| {
            let mut r = run.clone();
            r.custom_name = Some(name.into());
            r
        };
        // Control characters go, whitespace collapses, the ID is never cut.
        let messy = named("Fix\u{1b}[31m  the\n\tbug");
        assert_eq!(
            super::launch_tab_label(&messy),
            format!("Fix the bug [{}]", run.id)
        );
        // A whole CSI sequence goes (parameters, intermediates, final byte), in
        // both the 7-bit and the C1 form; a lone ESC drops alone.
        assert_eq!(
            super::launch_tab_label(&named("a\u{1b}[1;38;5;196mb\u{1b}[2 qc\u{9b}0md\u{1b}e")),
            format!("abcde [{}]", run.id)
        );
        // Bidi controls, zero-width characters and the BOM go; the ID stays last.
        let spoofed = named("evil\u{202e}gnp.exe\u{2066}x\u{2069}\u{200b}\u{200f}\u{feff} run");
        assert_eq!(
            super::launch_tab_label(&spoofed),
            format!("evilgnp.exex run [{}]", run.id)
        );
        assert!(super::launch_tab_label(&spoofed).ends_with(&format!(" [{}]", run.id)));
        let long = named(&"\u{e9}".repeat(200));
        let label = super::launch_tab_label(&long);
        assert_eq!(label.chars().count(), 48 + 2 + run.id.chars().count() + 1);
        assert!(
            label.ends_with(&format!("\u{2026} [{}]", run.id)),
            "{label}"
        );
        // A name of only control characters falls back to the CLI's name.
        assert_eq!(
            super::launch_tab_label(&named("\u{7}\u{7}")),
            format!("Codex [{}]", run.id)
        );
        // Without a recorded label an older run is found by its old label; the
        // recorded one wins after a rename.
        assert_eq!(
            super::recorded_launch_tab_label(&run),
            format!("codex {}", run.id)
        );
        let mut recorded = run.clone();
        recorded.tab_label = Some(super::launch_tab_label(&run));
        recorded.custom_name = Some("Renamed".into());
        assert_eq!(
            super::recorded_launch_tab_label(&recorded),
            format!("Agent 1 [{}]", run.id)
        );
    }
    #[test]
    fn tab_names_lose_every_escape_and_format_character_but_keep_the_text_after_a_broken_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "codex", "/tmp", "demo").unwrap();
        let name = |text: &str| {
            let mut r = run.clone();
            r.custom_name = Some(text.into());
            super::tab_name(&r)
        };
        let label = |text: &str| {
            let mut r = run.clone();
            r.custom_name = Some(text.into());
            super::launch_tab_label(&r)
        };
        // OSC ends at BEL or ST, whatever its payload; DCS, PM, APC and SOS too.
        assert_eq!(name("x\u{1b}]0;evil title\u{7}y"), "xy");
        assert_eq!(name("x\u{1b}]8;;http://e.example/\u{1b}\\y"), "xy");
        assert_eq!(
            name("x\u{1b}Pq#0;2;0;0;0\u{1b}\\y\u{1b}^pm\u{7}\u{1b}_apc\u{7}z"),
            "xyz"
        );
        assert_eq!(name("x\u{9d}0;title\u{9c}y"), "xy");
        // Two-byte escapes with an intermediate.
        assert_eq!(name("a\u{1b}(Bb\u{1b})0c\u{1b}#8d"), "abcd");
        // An escape that is cut off costs only itself.
        assert_eq!(name("name\u{1b}"), "name");
        assert_eq!(name("name\u{1b}["), "name");
        assert_eq!(name("name\u{1b}[12"), "name");
        assert_eq!(name("ab\u{1b}[12\u{7}cd"), "abcd");
        assert_eq!(name("ab\u{1b}[12\nrest of it"), "ab rest of it");
        assert_eq!(name("ab\u{1b}]no terminator here"), "abno terminator here");
        assert_eq!(name("ab\u{1b}Pno terminator here"), "abno terminator here");
        let far = format!("ab\u{1b}]{}\u{7}cd", "p".repeat(40));
        assert!(name(&far).ends_with("cd"), "{}", name(&far));
        assert!(name(&far).starts_with("ab"), "{}", name(&far));
        // A parameter run longer than the bound is not swallowed whole.
        let long = format!("a\u{1b}[{}mb", "1".repeat(100));
        let kept = name(&long);
        assert!(kept.starts_with("a111"), "{kept}");
        assert_eq!(kept.chars().count(), 48);
        assert!(label(&long).ends_with(&format!(" [{}]", run.id)));
        // Format characters (category Cf) go, each of the added ranges once.
        assert_eq!(
            name("a\u{ad}b\u{61c}c\u{180e}d\u{200b}e\u{2060}f\u{2064}g\u{206a}h\u{206f}i\u{fff9}j\u{fffb}k\u{e0001}l\u{e007f}m\u{202a}n\u{2066}o"),
            "abcdefghijklmno"
        );
        // Text that is left empty falls back to the CLI's name.
        assert_eq!(
            label("\u{1b}]0;t\u{7}\u{200b}\u{2060}"),
            format!("Codex [{}]", run.id)
        );
        // The cut counts only what is left: 48 characters stay whole, 49 are cut.
        let exact = format!("\u{1b}[31m{}{}", "\u{e9}".repeat(48), "\u{200b}".repeat(10));
        assert_eq!(name(&exact), "\u{e9}".repeat(48));
        let over = format!("\u{1b}[31m{}{}", "\u{e9}".repeat(49), "\u{200b}".repeat(10));
        assert_eq!(name(&over), format!("{}\u{2026}", "\u{e9}".repeat(47)));
        assert!(label(&over).ends_with(&format!(" [{}]", run.id)));
    }
    /// A run whose latest continuation is a resume with this request id.
    fn run_resuming(request: &str) -> crate::state::Run {
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let mut run = store.create_run(&ws.id, "codex", "/tmp", "demo").unwrap();
        run.continuations.push(
            serde_json::from_value(serde_json::json!({
                "request_id": request,
                "preview": {
                    "action": "resume",
                    "run_id": run.id,
                    "settings": {
                        "workflow_id": "", "workflow_revision": 0, "workflow_name": "",
                        "host": "local", "cwd": "/tmp", "cli": "codex", "model": null,
                        "instructions": "", "prompt": "", "final_prompt": ""
                    },
                    "target": {"backend": "tui", "session": "demo", "socket": null, "machine": null},
                    "spoke_id": null, "exited_ms": null, "native_session": null, "method": ""
                },
                "result_run_id": run.id,
                "at_ms": 1,
                "previous_pane": null, "previous_terminal": null,
                "previous_completed_ms": null,
                "previous_reported_status": null, "previous_reported_ms": null
            }))
            .unwrap(),
        );
        run
    }
    #[test]
    fn a_resume_is_looked_up_by_its_own_recorded_label_never_a_stale_one() {
        let mut run = run_resuming("req-2");
        let current = super::continuation_label(&run);
        assert!(current.ends_with(" resume req-2"), "{current}");
        // Recorded for this request: used as is, even after a rename.
        run.resume_tab_label = Some(current.clone());
        run.custom_name = Some("Renamed".into());
        assert_eq!(super::recorded_continuation_label(&run), current);
        // No recorded label (a resume from before labels were recorded): legacy.
        run.resume_tab_label = None;
        assert_eq!(
            super::recorded_continuation_label(&run),
            format!("codex {} resume req-2", run.id)
        );
        // The hub died after appending this resume but before recording its
        // label: the earlier resume's label must not bind the earlier tab.
        run.resume_tab_label = Some(format!("Agent 1 [{}] resume req-1", run.id));
        assert_eq!(
            super::recorded_continuation_label(&run),
            format!("codex {} resume req-2", run.id)
        );
    }
    #[test]
    fn a_resume_label_is_never_taken_from_an_earlier_request_whose_id_ends_alike() {
        let with_earlier = |earlier: &str, current: &str| {
            let mut run = run_resuming(current);
            let mut attempt = run.continuations[0].clone();
            attempt.request_id = earlier.into();
            run.continuations.insert(0, attempt);
            run
        };
        let legacy =
            |run: &crate::state::Run, current: &str| format!("codex {} resume {current}", run.id);
        // The earlier request id contains the current one: its label also ends
        // with " resume 1", but it belongs to the earlier request.
        let mut run = with_earlier("a resume 1", "1");
        let stale = format!("{} resume a resume 1", super::launch_tab_label(&run));
        assert!(stale.ends_with(" resume 1"));
        run.resume_tab_label = Some(stale);
        assert_eq!(super::recorded_continuation_label(&run), legacy(&run, "1"));
        // The part before the request ends with an earlier request's marker.
        let mut run = with_earlier("7", "1");
        run.resume_tab_label = Some(format!(
            "{} resume 7 resume 1",
            super::launch_tab_label(&run)
        ));
        assert_eq!(super::recorded_continuation_label(&run), legacy(&run, "1"));
        // An id that is only a suffix of the earlier one does not match it.
        let mut run = with_earlier("req-1", "1");
        run.resume_tab_label = Some(format!("{} resume req-1", super::launch_tab_label(&run)));
        assert_eq!(super::recorded_continuation_label(&run), legacy(&run, "1"));
        // Nothing before the request is not a label this launch made.
        let mut run = with_earlier("req-1", "req-2");
        run.resume_tab_label = Some(" resume req-2".into());
        assert_eq!(
            super::recorded_continuation_label(&run),
            legacy(&run, "req-2")
        );
        // The exact label wins even when this request's id ends with an earlier one.
        let mut run = with_earlier("x", "y resume x");
        let exact = super::continuation_label(&run);
        run.resume_tab_label = Some(exact.clone());
        assert_eq!(super::recorded_continuation_label(&run), exact);
        // The exact label of this request is used, and so is a renamed one.
        let mut run = with_earlier("req-1", "req-2");
        let exact = super::continuation_label(&run);
        run.resume_tab_label = Some(exact.clone());
        assert_eq!(super::recorded_continuation_label(&run), exact);
        run.custom_name = Some("Renamed".into());
        assert_eq!(super::recorded_continuation_label(&run), exact);
        // Recorded for this request, then renamed: the old name still binds it.
        run.resume_tab_label = Some(format!("Old name [{}] resume req-2", run.id));
        assert_eq!(
            super::recorded_continuation_label(&run),
            format!("Old name [{}] resume req-2", run.id)
        );
    }
    #[tokio::test]
    async fn state_and_socket_locks_keep_their_own_failure_wording() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let held = super::lock_state_directory(&state, "hub.lock", "hub daemon").unwrap();
        let again = super::lock_state_directory(&state, "hub.lock", "hub daemon").unwrap_err();
        assert_eq!(
            again.to_string(),
            format!("a hub daemon is already using {}", state.display())
        );
        drop(held);
        super::lock_state_directory(&state, "hub.lock", "hub daemon").unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), state.join("planted.lock"))
            .unwrap();
        let planted =
            super::lock_state_directory(&state, "planted.lock", "hub daemon").unwrap_err();
        assert!(
            planted
                .to_string()
                .starts_with("opening hub daemon state lock "),
            "{planted:#}"
        );

        let socket = dir.path().join("hub.sock");
        let bound = super::bind_role(&socket, "spoke").unwrap();
        let again = super::bind_role(&socket, "spoke").unwrap_err();
        assert!(
            again
                .to_string()
                .starts_with("a spoke is already listening on "),
            "{again:#}"
        );
        drop(bound);
        let planted = dir.path().join("planted.sock");
        std::os::unix::fs::symlink(
            dir.path().join("elsewhere"),
            dir.path().join(".drover-planted.sock.lock"),
        )
        .unwrap();
        let refused = super::bind_role(&planted, "spoke").unwrap_err();
        assert!(
            refused.to_string().starts_with("opening socket lock "),
            "{refused:#}"
        );
    }
    #[test]
    fn an_old_spoke_and_an_offline_host_give_actionable_markview_errors() {
        let old = Hub::remote_markview_error(
            "linux",
            crate::herdr::HerdrError {
                kind: "spoke_unsupported".into(),
                message: "host does not recognize `markview_open` (build x)".into(),
            },
        )
        .to_string();
        assert!(old.contains("markview_open") && old.contains("Upgrade Drover on host linux"));
        let offline = Hub::remote_markview_error(
            "linux",
            crate::herdr::HerdrError {
                kind: "host_unreachable".into(),
                message: "connection refused".into(),
            },
        )
        .to_string();
        assert!(offline.contains("not reachable") && offline.contains("not changed"));
    }

    #[tokio::test]
    async fn oversized_request_is_rejected_before_contacting_the_daemon() {
        let result = call(
            Path::new("/nonexistent-drover-line-limit.sock"),
            &serde_json::json!({"op":"create_project","name":"x".repeat(1 << 20)}),
        )
        .await
        .unwrap();
        assert_eq!(result["ok"], false);
        assert_eq!(result["error"], "request line exceeds 1048576 bytes");
    }

    #[tokio::test]
    async fn daemon_disconnect_during_reply_reports_uncertain_outcome() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("hub.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        for reply in [b"".as_slice(), b"{\"ok\":tr"] {
            let server = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut request = String::new();
                stream.read_line(&mut request).await.unwrap();
                stream.get_mut().write_all(reply).await.unwrap();
            };
            let (result, ()) = tokio::join!(call(&socket, &Request::Overview), server);
            let error = result.unwrap_err().to_string();
            assert!(
                error.contains("closed the connection before replying"),
                "{error}"
            );
            assert!(error.contains("may not have been applied"), "{error}");
        }
    }

    #[tokio::test]
    async fn concurrent_binds_cannot_replace_the_winner() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("hub.sock");
        let ready = std::sync::Barrier::new(2);
        let runtime = tokio::runtime::Handle::current();
        let results = std::thread::scope(|threads| {
            let bind = || {
                let _runtime = runtime.enter();
                super::bind_with(
                    &socket,
                    "hub daemon",
                    "",
                    |_| Ok(()),
                    || {
                        ready.wait();
                    },
                )
            };
            let first = threads.spawn(bind);
            let second = threads.spawn(bind);
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert_eq!(
            results.iter().filter(|result| result.is_ok()).count(),
            1,
            "{results:?}"
        );
        // The loser's private staging directory must not outlive it.
        let mut names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["hub.sock"], "staging debris");
        let winner = results.into_iter().find_map(|result| result.ok()).unwrap();
        let client = tokio::net::UnixStream::connect(&socket).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), winner.accept())
            .await
            .unwrap()
            .unwrap();
        drop(client);
    }

    use super::*;
    #[test]
    fn answer_wait_deadline_includes_transport_grace() {
        let wait = serde_json::json!({"op":"wait_answer","wait_ms":45000});
        let nested = serde_json::json!({"op":"agent","request":wait});
        assert_eq!(call_deadline(&wait), Duration::from_secs(75));
        assert_eq!(call_deadline(&nested), Duration::from_secs(75));
        assert_eq!(
            call_deadline(&serde_json::json!({"op":"overview"})),
            Duration::from_secs(30)
        );
        // F2b #20: compound source operations outlast their 70 s timeout chains.
        for op in [
            "resolve_map_decision",
            "launch_source",
            "register_artifact_map",
        ] {
            assert!(
                call_deadline(&serde_json::json!({"op":op})) >= Duration::from_secs(75),
                "{op}"
            );
        }
    }

    /// A daemon that answers one request after `delay` of (paused) time.
    async fn slow_daemon(socket: &Path, delay: Duration) -> tokio::task::JoinHandle<()> {
        let listener = UnixListener::bind(socket).unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            tokio::time::sleep(delay).await;
            let _ = reader.get_mut().write_all(b"{\"ok\":true}\n").await;
        })
    }

    #[tokio::test(start_paused = true)]
    async fn call_gives_up_at_its_deadline_and_says_the_request_may_still_complete() {
        // F2b #32/#20: the flat deadline applies to ordinary requests only.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("slow.sock");
        let _server = slow_daemon(&socket, Duration::from_secs(40)).await;
        let error = call(&socket, &serde_json::json!({"op":"overview"}))
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("may still complete"),
            "{error:#}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn call_waits_out_a_long_answer_wait_and_a_compound_source_operation() {
        // F2b #32/#20: a flat 30 s call() would cut these off.
        for request in [
            serde_json::json!({"op":"wait_answer","wait_ms":45000}),
            serde_json::json!({"op":"resolve_map_decision"}),
        ] {
            let dir = tempfile::tempdir_in("/tmp").unwrap();
            let socket = dir.path().join("slow.sock");
            let _server = slow_daemon(&socket, Duration::from_secs(50)).await;
            let reply = call(&socket, &request).await.unwrap();
            assert_eq!(reply["ok"], true, "{request}");
        }
    }

    #[tokio::test]
    async fn nested_remote_answer_wait_receives_the_daemon_reply() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("wait.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            reader
                .get_mut()
                .write_all(b"{\"ok\":true}\n")
                .await
                .unwrap();
        });
        let result = call(&socket, &serde_json::json!({"op":"agent", "token":"capability", "request":{"op":"wait_answer", "wait_ms":45000}})).await;
        server.abort();
        assert_eq!(result.unwrap()["ok"], true);
    }

    #[tokio::test]
    async fn local_agent_reports_cannot_supply_execution_host_file_observations() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let run = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let w = store.create_workstream(&p.id, "W").unwrap();
            store.create_run(&w.id, "claude", "/tmp", "none").unwrap()
        };
        let result = hub
            .handle(Request::ReportArtifact {
                declared_type: None,
                type_detection: None,
                run_id: run.id,
                report_id: "spoof".into(),
                reference: crate::artifacts::ArtifactReference::ExecutionFile {
                    host: "local".into(),
                    path: "/tmp/x".into(),
                    resolved_path: Some("/nonexistent/other".into()),
                    access: "Available (verified by Drover)".into(),
                },
                group: None,
                title: "Spoof".into(),
                handoff: false,
            })
            .await;
        assert!(
            matches!(result, Response::Err { .. }),
            "agent supplied an execution-host observation: {result:?}"
        );
        assert!(hub
            .store
            .lock()
            .unwrap()
            .data
            .artifact_data
            .artifacts
            .is_empty());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn binding_preserves_a_live_socket_with_a_full_backlog() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().join("hub.sock");
        let live = bind(&path).unwrap();
        // SAFETY: listen adjusts the backlog of the valid listener.
        assert_eq!(unsafe { libc::listen(live.as_raw_fd(), 1) }, 0);
        let original = std::fs::metadata(&path).unwrap().ino();
        let mut queued = Vec::new();
        for _ in 0..8 {
            match std::os::unix::net::UnixStream::connect(&path) {
                Ok(client) => queued.push(client),
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => break,
                Err(error) => panic!("unexpected backlog error: {error}"),
            }
        }
        assert!(queued.len() < 8, "the socket backlog did not fill");
        let conflict = bind(&path);
        assert!(
            conflict.is_err(),
            "a full backlog must not make a live socket replaceable"
        );
        assert_eq!(std::fs::metadata(&path).unwrap().ino(), original);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn overlong_staging_socket_error_names_the_requested_socket() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let parent = root.join("x".repeat(96 - root.as_os_str().len()));
        std::fs::create_dir(&parent).unwrap();
        let path = parent.join("s");
        assert_eq!(path.as_os_str().len(), 99);
        let error = bind(&path).unwrap_err();
        let detail = format!("{error:#}");
        assert!(
            detail.contains("staging socket path is too long"),
            "{detail}"
        );
        assert!(detail.contains(path.to_str().unwrap()), "{detail}");
    }

    #[tokio::test]
    async fn binding_refuses_a_short_alias_for_an_overlong_canonical_socket() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let long = dir.path().join("a".repeat(110));
        std::fs::create_dir(&long).unwrap();
        let alias = dir.path().join("short");
        std::os::unix::fs::symlink(&long, &alias).unwrap();
        let result = bind(&alias.join("hub.sock"));
        assert!(
            result.is_err(),
            "canonical MCP socket address cannot fit sockaddr_un"
        );
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("shorter --state-dir"));
        assert!(!long.join("hub.sock").exists());
    }

    /// `bind` after a lease was dropped. Another test's child can sit between
    /// fork and exec holding copies of the lease flock and listener fds (every
    /// fd we open is CLOEXEC, so this ends at exec), which makes a released
    /// lease look live. Retry only that transient refusal, bounded.
    fn bind_settled(path: &Path) -> Result<BoundSocket> {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match bind(path) {
                Err(error)
                    if error.to_string().contains("already listening")
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                result => return result,
            }
        }
    }

    /// `bind_with` for a socket whose previous listener was dropped, retrying the
    /// same transient refusal as [`bind_settled`].
    fn rebind_with_identity(socket: &Path, previous: &str) -> Result<tokio::net::UnixListener> {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match super::bind_with(socket, "hub daemon", previous, |_| Ok(()), || {}) {
                Err(error)
                    if error.to_string().contains("already listening")
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                result => return result,
            }
        }
    }

    #[tokio::test]
    async fn binding_refuses_live_and_stale_unleased_sockets_with_recovery_steps() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("hub.sock");
        let live = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let original = std::fs::symlink_metadata(&socket).unwrap().ino();
        let assert_refused = || {
            let error = bind(&socket).unwrap_err().to_string();
            assert!(error.contains("stop the old hub daemon"), "{error}");
            assert!(error.contains("remove the socket"), "{error}");
            assert_eq!(std::fs::symlink_metadata(&socket).unwrap().ino(), original);
        };
        assert_refused();
        let _client = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        live.accept().unwrap();
        drop(live);
        assert_refused();
        std::fs::remove_file(&socket).unwrap();
        drop(bind_settled(&socket).unwrap());
        std::fs::remove_file(&socket).unwrap();
        let later_legacy = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let error = bind_settled(&socket).unwrap_err().to_string();
        assert!(error.contains("Unleased socket"), "{error}");
        let _client = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        later_legacy.accept().unwrap();
    }

    #[tokio::test]
    async fn a_leased_socket_stays_ours_after_chmod_or_a_crash_before_the_lease_write() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("hub.sock");
        drop(bind(&socket).unwrap());
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o660)).unwrap();
        std::fs::hard_link(&socket, dir.path().join("extra")).unwrap();
        std::fs::remove_file(dir.path().join("extra")).unwrap();
        drop(
            bind_settled(&socket)
                .expect("our own stale socket must be replaced after a metadata change"),
        );
        // A kill after publication but before the lease write leaves the lease
        // naming the identity recorded before publication.
        std::fs::remove_file(&socket).unwrap();
        let mut recorded = String::new();
        let listener = super::bind_with(
            &socket,
            "hub daemon",
            "",
            |identity| {
                recorded = identity.to_owned();
                Ok(())
            },
            || {},
        )
        .unwrap();
        drop(listener);
        drop(
            rebind_with_identity(&socket, &recorded)
                .expect("socket published before the lease write must still be recognised"),
        );
    }

    #[tokio::test]
    async fn a_changed_device_number_does_not_strand_our_own_stale_socket() {
        // F2b #3: a remount renumbers st_dev; the lease must still match.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("hub.sock");
        let lease = dir.path().join(".drover-hub.sock.lock");
        drop(bind(&socket).unwrap());
        let recorded = std::fs::read_to_string(&lease).unwrap();
        assert_eq!(
            recorded.split(':').count(),
            3,
            "no device number: {recorded}"
        );
        // A lease written by the earlier build carried a (now different) device.
        std::fs::write(&lease, format!("987654321:{recorded}")).unwrap();
        drop(bind_settled(&socket).expect("a legacy four-field lease must still be recognised"));
        // And a modern lease survives whatever the device number does.
        drop(bind_settled(&socket).expect("a three-field lease is recognised"));
    }

    #[tokio::test]
    async fn the_lease_identity_is_durable_before_the_socket_is_published() {
        // F2b #32: restoring record-after-publish brings back "Unleased socket".
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("hub.sock");
        let recorded = std::cell::Cell::new(false);
        let listener = super::bind_with(
            &socket,
            "hub daemon",
            "",
            |_| {
                recorded.set(true);
                Ok(())
            },
            || {
                assert!(
                    recorded.get(),
                    "identity must be recorded before publication"
                );
                assert!(!socket.exists(), "socket must not exist before publication");
            },
        )
        .unwrap();
        assert!(socket.exists());
        drop(listener);
        // A failed lease write must publish nothing and leave no staging debris.
        std::fs::remove_file(&socket).unwrap();
        let failed = super::bind_with(
            &socket,
            "hub daemon",
            "",
            |_| anyhow::bail!("disk full"),
            || panic!("must not publish after a failed lease write"),
        );
        assert!(failed.is_err());
        assert!(!socket.exists());
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(leftovers.is_empty(), "staging debris: {leftovers:?}");
    }

    #[tokio::test]
    async fn a_symlinked_lease_is_refused_not_followed() {
        // F2b #32: O_NOFOLLOW keeps a planted link from being truncated.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("hub.sock");
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "precious").unwrap();
        std::os::unix::fs::symlink(&victim, dir.path().join(".drover-hub.sock.lock")).unwrap();
        assert!(bind(&socket).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
    }

    #[tokio::test]
    async fn binding_preserves_non_socket_paths_and_replaces_only_stale_sockets() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().join("hub.sock");
        std::fs::write(&path, "precious data").unwrap();
        assert!(bind(&path).is_err(), "regular file must be refused");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "precious data");
        std::fs::remove_file(&path).unwrap();
        let target = dir.path().join("missing");
        symlink(&target, &path).unwrap();
        assert!(bind(&path).is_err(), "dangling symlink must be refused");
        assert_eq!(std::fs::read_link(&path).unwrap(), target);
        std::fs::remove_file(&path).unwrap();
        let live = bind(&path).unwrap();
        assert!(bind(&path).is_err(), "live socket must be refused");
        drop(live);
        let replacement = bind_settled(&path).expect("stale socket was not replaced");
        drop(replacement);
    }

    #[test]
    fn reconnect_requires_successful_start_and_recorded_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        let mut run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        run.agent_session = None;
        let tab = NewTab {
            pane_id: "p".into(),
            terminal_id: Some("t".into()),
            tab_id: None,
        };
        let pane:Pane=serde_json::from_value(serde_json::json!({"pane_id":"p","terminal_id":"t","focused":false,"agent":"claude","agent_session":"recorded"})).unwrap();
        assert!(reconciled_session(
            &run,
            &tab,
            &Outcome::Unrecorded,
            std::slice::from_ref(&pane)
        )
        .is_none());
        assert!(
            reconciled_session(&run, &tab, &Outcome::Started, std::slice::from_ref(&pane))
                .is_none()
        );
        let failure = Outcome::Done(Err(HerdrError {
            kind: "unavailable".into(),
            message: "failed start".into(),
        }));
        assert!(reconciled_session(&run, &tab, &failure, std::slice::from_ref(&pane)).is_none());
        let start = Outcome::Done(Ok(serde_json::to_value(&pane).unwrap()));
        assert_eq!(
            reconciled_session(&run, &tab, &start, std::slice::from_ref(&pane)).as_deref(),
            Some("recorded")
        );
        let mut replacement = pane.clone();
        replacement.agent_session = Some("replacement".into());
        assert!(reconciled_session(&run, &tab, &start, &[replacement]).is_none());
        run.agent_session = Some("other pin".into());
        assert!(reconciled_session(&run, &tab, &start, &[pane]).is_none());
    }

    fn hub(dir: &Path) -> Arc<Hub> {
        let mut store = Store::open(dir.join("state.json")).unwrap();
        store.data.local_herdr_target = Some(crate::herdr::HerdrTarget::tui("none"));
        store.save().unwrap();
        Arc::new(Hub {
            authentication: Default::default(),
            authentication_admissions: Default::default(),
            authentication_confirmations: Default::default(),
            store: Arc::new(Mutex::new(store)),
            herdr: HerdrClient::new("herdr-unused", "none"),
            remotes: Mutex::new(BTreeMap::new()),
            settings: Mutex::new(crate::settings::Settings::open(dir, Default::default()).unwrap()),
            mcp: McpSetup {
                exe: "drover".into(),
                socket: dir.join("hub.sock"),
                dir: dir.join("mcp"),
            },
            answered: tokio::sync::Notify::new(),
            client_versions: Mutex::default(),
            auto_close_graces: Mutex::default(),
            interactions: tokio::sync::Mutex::new(()),
            workspace_lock: tokio::sync::Mutex::new(()),
            host_observations: Mutex::new(Weak::new()),
            host_snapshot: Mutex::new(None),
            github_observations: tokio::sync::Mutex::new(()),
            github_session: Default::default(),
            github_checked: Default::default(),
            github_pressed: Default::default(),
            reconcile_retries: Default::default(),
            absences: Default::default(),
            source_launches: Default::default(),
            source_observations: Mutex::new(HashMap::new()),
            local_map_reads: Arc::default(),
            active_waits: Mutex::new(HashMap::new()),
            resuming_prompts: Mutex::new(HashSet::new()),
            wake_claim_failures_logged: Mutex::default(),
            history_reader: Arc::new(tokio::sync::Mutex::new(crate::history::Reader::default())),
        })
    }

    #[test]
    fn a_failed_wake_claim_is_logged_once_per_question() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, _, _) = authentication_hub(dir.path(), "{}");
        let error = anyhow::anyhow!("disk full");
        assert!(hub.log_wake_claim_failure("q-1", &error));
        assert!(!hub.log_wake_claim_failure("q-1", &error));
        assert!(!hub.log_wake_claim_failure("q-1", &error));
        assert!(hub.log_wake_claim_failure("q-2", &error));
    }

    #[test]
    fn a_logged_wake_claim_failure_is_forgotten_once_the_question_leaves_the_claim_state() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, _, _) = authentication_hub(dir.path(), "{}");
        let error = anyhow::anyhow!("disk full");
        let (waiting, delivered) = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("P").unwrap();
            let ws = store.create_workstream(&project.id, "W").unwrap();
            let run = store.create_run(&ws.id, "claude", "/tmp", "test").unwrap();
            let mut ids = Vec::new();
            for _ in 0..2 {
                let q = store.ask_question(&run.id, "Which?", &[]).unwrap();
                store.data.questions.last_mut().unwrap().status = QuestionStatus::AnswerSaved;
                ids.push(q.id);
            }
            (ids[0].clone(), ids[1].clone())
        };
        for id in [&waiting, &delivered, &"gone".to_string()] {
            assert!(hub.log_wake_claim_failure(id, &error));
        }
        // Still waiting: stays logged. Left the state or deleted: forgotten.
        hub.store
            .lock()
            .unwrap()
            .data
            .questions
            .iter_mut()
            .find(|q| q.id == delivered)
            .unwrap()
            .status = QuestionStatus::Delivered;
        hub.prune_wake_claim_failures();
        assert_eq!(hub.wake_claim_failures_logged.lock().unwrap().len(), 1);
        assert!(!hub.log_wake_claim_failure(&waiting, &error));
        assert!(hub.log_wake_claim_failure(&delivered, &error));
        // A claimed question (outcome set) is forgotten too.
        hub.store
            .lock()
            .unwrap()
            .data
            .questions
            .iter_mut()
            .find(|q| q.id == waiting)
            .unwrap()
            .wake_outcome = Some(InputOutcome::Sending);
        hub.prune_wake_claim_failures();
        assert!(hub.wake_claim_failures_logged.lock().unwrap().is_empty());
    }

    fn authentication_hub(
        dir: &Path,
        reply: &str,
    ) -> (Arc<Hub>, String, crate::workflow::EffectiveLaunch) {
        use std::os::unix::fs::PermissionsExt;
        let executable = dir.join("claude");
        std::fs::write(
            &executable,
            crate::cli_auth::owned_claude_status_script(&format!(
                "printf '%s\\n' '{}'\nexit {}\n",
                reply.replace('\'', "'\\''"),
                if reply.contains("false") { 1 } else { 0 }
            )),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut h = hub(dir);
        Arc::get_mut(&mut h).unwrap().herdr = HerdrClient::new("owned-uninstalled-herdr", "none")
            .with_path(dir.to_string_lossy().into_owned());
        let workstream = {
            let mut store = h.store.lock().unwrap();
            let project = store.create_project("Auth project").unwrap();
            store
                .create_workstream(&project.id, "Auth work")
                .unwrap()
                .id
        };
        let settings = h
            .direct_launch(
                &workstream,
                dir.to_str().unwrap(),
                Some("claude"),
                None,
                Some(LOCAL_HOST),
                None,
            )
            .unwrap();
        (h, workstream, settings)
    }
    #[test]
    fn direct_launch_resolves_the_owning_projects_checkout_for_the_selected_host() {
        let dir = tempfile::tempdir().unwrap();
        let h = hub(dir.path());
        let (alpha, beta, bare) = {
            let mut store = h.store.lock().unwrap();
            let mut ids = Vec::new();
            for (name, checkouts) in [
                (
                    "Alpha",
                    vec![("local", "/alpha"), ("linux", "/remote/alpha")],
                ),
                ("Beta", vec![("local", "/beta"), ("linux", "/remote/beta")]),
                ("Bare", vec![]),
            ] {
                let project = store.create_project(name).unwrap();
                let map = checkouts
                    .into_iter()
                    .map(|(host, path)| (host.to_string(), path.to_string()))
                    .collect();
                let default_host = (name == "Beta").then(|| "linux".to_string());
                store
                    .configure_project(&project.id, default_host, map)
                    .unwrap();
                ids.push(store.create_workstream(&project.id, "Work").unwrap().id);
            }
            (ids[0].clone(), ids[1].clone(), ids[2].clone())
        };
        let resolve = |ws: &str, cwd: &str, host: Option<&str>| {
            h.direct_launch(ws, cwd, Some("claude"), None, host, None)
        };
        let local = resolve(&alpha, "", None).unwrap();
        assert_eq!(
            (local.host.as_str(), local.cwd.as_str()),
            ("local", "/alpha")
        );
        let remote = resolve(&alpha, "  ", Some("linux")).unwrap();
        assert_eq!(remote.cwd, "/remote/alpha");
        let beta_local = resolve(&beta, "", Some("local")).unwrap();
        assert_eq!(beta_local.cwd, "/beta", "never Alpha's checkout");
        let inherited = resolve(&beta, "", None).unwrap();
        assert_eq!(
            (inherited.host.as_str(), inherited.cwd.as_str()),
            ("linux", "/remote/beta")
        );
        let explicit = resolve(&beta, "/owner/override", None).unwrap();
        assert_eq!(explicit.cwd, "/owner/override");
        for host in [None, Some("local"), Some("linux")] {
            let error = resolve(&bare, "", host).unwrap_err().to_string();
            assert!(
                error.contains("project checkout is missing for host"),
                "{error}"
            );
            assert!(
                !error.contains("/alpha") && !error.contains("/beta"),
                "{error}"
            );
        }
        assert!(resolve(&alpha, "", Some("elsewhere"))
            .unwrap_err()
            .to_string()
            .contains("missing for host elsewhere"));
    }
    fn direct_auth_request(workstream: &str, dir: &Path) -> Request {
        Request::LaunchRun {
            agent_kind: None,
            workstream_id: workstream.into(),
            cwd: dir.to_string_lossy().into(),
            cli: Some("claude".into()),
            prompt: None,
            host: Some(LOCAL_HOST.into()),
        }
    }
    #[tokio::test]
    async fn accepted_source_receipt_precedes_removed_host_and_changed_context() {
        let dir = tempfile::tempdir().unwrap();
        let h = hub(dir.path());
        let (workstream, accepted) = {
            let mut store = h.store.lock().unwrap();
            let project = store.create_project("Accepted source").unwrap();
            let workstream = store
                .create_workstream(&project.id, "Original destination")
                .unwrap();
            let run = store
                .create_run(
                    &workstream.id,
                    "claude",
                    "/original-checkout",
                    "original-session",
                )
                .unwrap();
            (workstream.id, run.id)
        };
        let settings = h
            .direct_launch(
                &workstream,
                "/original-checkout",
                Some("claude"),
                Some("Frozen task"),
                Some("removed-host"),
                None,
            )
            .unwrap();
        let registration = crate::planning::MapSource {
            host: "removed-host".into(),
            checkout: "/original-checkout".into(),
            path: "map.md".into(),
            spoke_id: Some("original-spoke".into()),
            herdr_session: "original-session".into(),
        };
        let expected = crate::planning::SourcePreview {
            request: crate::planning::SourceRequest::Map {
                map_id: "removed-map".into(),
                ticket: 1,
            },
            options: Default::default(),
            source: crate::planning::RunSource::Map {
                map_id: "removed-map".into(),
                ticket: 1,
                ticket_path: "issues/01-owned.md".into(),
                revision: "original-revision".into(),
                source: registration.clone(),
                registration: Box::new(registration),
            },
            settings,
            execution_spoke_id: Some("original-spoke".into()),
            execution_session: Some("original-session".into()),
        };
        {
            let mut store = h.store.lock().unwrap();
            store
                .update_run(&accepted, |run| {
                    run.host = "removed-host".into();
                    run.status = RunStatus::Unknown;
                    run.source_request_id = Some("accepted-source".into());
                    run.source_preview = Some(expected.clone());
                    run.source_stage = Some(crate::planning::SourceStage::Claimed);
                    run.launch = Some(expected.settings.clone());
                })
                .unwrap();
            store.data.launch_defaults.cli = "opencode".into();
            store.save().unwrap();
        }
        assert!(h.herdr_for("removed-host").is_err());
        assert!(h.store.lock().unwrap().data.planning.maps.is_empty());
        let before = serde_json::to_value(&h.store.lock().unwrap().data).unwrap();
        for _ in 0..2 {
            match h
                .handle(Request::LaunchSource {
                    request_id: "accepted-source".into(),
                    expected: Box::new(expected.clone()),
                })
                .await
            {
                Response::Run { ok: true, run } => assert_eq!(run.id, accepted),
                other => panic!("accepted receipt was hidden by a fresh check: {other:?}"),
            }
        }
        match h
            .handle(Request::Wayfinder {
                map: "removed-map".into(),
                ticket: 1,
                request_id: "accepted-source".into(),
            })
            .await
        {
            Response::Run { ok: true, run } => assert_eq!(run.id, accepted),
            other => panic!("Wayfinder hid a canonical accepted receipt: {other:?}"),
        }
        assert!(matches!(
            h.handle(Request::Wayfinder {
                map: "removed-map".into(),
                ticket: 2,
                request_id: "accepted-source".into(),
            })
            .await,
            Response::Err { ok: false, .. }
        ));
        for changed in [
            crate::planning::SourcePreview {
                request: crate::planning::SourceRequest::Map {
                    map_id: "another-map".into(),
                    ticket: 1,
                },
                ..expected.clone()
            },
            crate::planning::SourcePreview {
                request: crate::planning::SourceRequest::Map {
                    map_id: "removed-map".into(),
                    ticket: 2,
                },
                ..expected.clone()
            },
            crate::planning::SourcePreview {
                execution_session: Some("different-session".into()),
                ..expected.clone()
            },
            crate::planning::SourcePreview {
                settings: crate::workflow::EffectiveLaunch {
                    final_prompt: "Different task".into(),
                    ..expected.settings.clone()
                },
                ..expected.clone()
            },
        ] {
            assert!(h
                .launch_source("accepted-source", &changed)
                .await
                .unwrap_err()
                .to_string()
                .contains("request ID belongs to another launch"));
        }
        assert!(h
            .launch_source("genuinely-new-source", &expected)
            .await
            .is_err());
        assert_eq!(
            serde_json::to_value(&h.store.lock().unwrap().data).unwrap(),
            before
        );
        assert!(
            h.source_launches.lock().unwrap().is_empty(),
            "accepted reads never entered a fresh host launch gate"
        );
        assert!(h.authentication_admissions.lock().unwrap().is_empty());
        assert!(h.authentication_confirmations.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn wayfinder_freezes_source_request_before_authentication_and_cannot_bypass_it() {
        let dir = tempfile::tempdir().unwrap();
        let (h, workstream, _) = authentication_hub(dir.path(), "unparseable owned status");
        std::fs::create_dir(dir.path().join("issues")).unwrap();
        std::fs::write(dir.path().join("map.md"), "# Owned auth map\n").unwrap();
        let ticket = dir.path().join("issues/01-owned.md");
        std::fs::write(
            &ticket,
            "# Owned ticket\nType: build\nStatus: open\n\n## Demo\nFixture only.\n",
        )
        .unwrap();
        let project = {
            let mut store = h.store.lock().unwrap();
            let id = store
                .data
                .workstreams
                .iter()
                .find(|ws| ws.id == workstream)
                .unwrap()
                .project_id
                .clone();
            store
                .data
                .projects
                .iter_mut()
                .find(|project| project.id == id)
                .unwrap()
                .checkouts
                .insert(LOCAL_HOST.into(), dir.path().to_string_lossy().into());
            store.save().unwrap();
            id
        };
        let map = h
            .register_map(None, &project, LOCAL_HOST, "map.md", Some(&workstream))
            .await
            .unwrap();
        let request_id = "owned-wayfinder-auth";
        let (id, preview) = match h
            .handle(Request::Wayfinder {
                map: map.id.clone(),
                ticket: 1,
                request_id: request_id.into(),
            })
            .await
        {
            Response::AuthenticationRequired {
                confirmation_id: Some(id),
                preview,
                ..
            } => (id, preview),
            other => {
                panic!("Wayfinder did not expose its source authentication challenge: {other:?}")
            }
        };
        let pending = {
            let all = h.authentication_confirmations.lock().unwrap();
            let pending = all.get(&id).unwrap();
            assert_eq!(pending.settings, preview);
            serde_json::from_value::<Request>(pending.request.clone()).unwrap()
        };
        match pending {
            Request::LaunchSource {
                request_id: stored_id,
                expected,
            } => {
                assert_eq!(stored_id, request_id);
                assert_eq!(expected.settings, preview);
                assert_eq!(
                    expected.request,
                    crate::planning::SourceRequest::Map {
                        map_id: map.id.clone(),
                        ticket: 1
                    }
                );
            }
            other => panic!("confirmation stored an unfrozen command: {other:?}"),
        }
        assert!(h.store.lock().unwrap().data.runs.is_empty());
        assert!(!std::fs::read_to_string(&ticket)
            .unwrap()
            .contains("Drover claim:"));
        assert!(matches!(
            h.dispatch(
                Request::Wayfinder {
                    map: map.id,
                    ticket: 1,
                    request_id: "alternate-wayfinder".into(),
                },
                None
            )
            .await,
            Response::Err { ok: false, .. }
        ));
        h.settings.lock().unwrap().document.revision += 1;
        assert!(matches!(
            h.handle(Request::ConfirmAuthentication {
                confirmation_id: id
            })
            .await,
            Response::AuthenticationResult { ok: false, .. }
        ));
        assert!(h.store.lock().unwrap().data.runs.is_empty());
        assert!(!std::fs::read_to_string(ticket)
            .unwrap()
            .contains("Drover claim:"));
        assert!(h.authentication_admissions.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn authentication_blocks_definitive_signed_out_preflight_across_launch_families() {
        let dir = tempfile::tempdir().unwrap();
        let (h, workstream, settings) =
            authentication_hub(dir.path(), r#"{"loggedIn":false,"authMethod":"none"}"#);
        let source = crate::planning::SourcePreview {
            request: crate::planning::SourceRequest::Document {
                attachment_id: "owned-doc".into(),
            },
            options: Default::default(),
            source: crate::planning::RunSource::Document {
                artifact_id: "owned-artifact".into(),
                attachment_id: "owned-doc".into(),
                attachment_revision: 0,
                reference: crate::planning::DocumentReference::Url {
                    url: "https://example.invalid/owned".into(),
                },
            },
            settings: settings.clone(),
            execution_spoke_id: None,
            execution_session: Some("none".into()),
        };
        let continuation = crate::continuation::Preview {
            action: crate::continuation::Action::LaunchAgain,
            run_id: "not-yet-admitted".into(),
            settings: settings.clone(),
            target: h.herdr.target(),
            spoke_id: None,
            exited_ms: Some(1),
            native_session: None,
            method: "owned fixture".into(),
        };
        let requests = vec![
            direct_auth_request(&workstream, dir.path()),
            Request::LaunchWorkflow {
                request_id: "owned-workflow".into(),
                workstream_id: workstream.clone(),
                options: crate::workflow::LaunchOptions {
                    workflow_id: String::new(),
                    prompt: String::new(),
                    ..Default::default()
                },
                expected: Box::new(settings.clone()),
            },
            Request::LaunchSource {
                request_id: "owned-source".into(),
                expected: Box::new(source),
            },
            Request::ContinueRun {
                request_id: "owned-continuation".into(),
                expected: Box::new(continuation),
            },
        ];
        for request in requests {
            match h.handle(request).await {
                Response::AuthenticationRequired {
                    authentication,
                    confirmation_id,
                    ..
                } => {
                    assert_eq!(authentication.status, crate::cli_auth::Status::SignedOut);
                    assert!(
                        confirmation_id.is_none(),
                        "known signed-out has no bypass ID"
                    );
                }
                other => panic!("unexpected response {other:?}"),
            }
        }
        assert!(h.store.lock().unwrap().data.runs.is_empty());
        assert!(h.authentication_confirmations.lock().unwrap().is_empty());
        assert!(h.authentication_admissions.lock().unwrap().is_empty());
        assert!(
            h.take_authentication_admission(&format!("direct:{workstream}"), &settings)
                .is_err(),
            "internal alternate entry point has no permit"
        );
    }
    #[test]
    fn identical_launches_confirmed_together_each_keep_their_own_admission() {
        let observation = |id: &str| crate::cli_auth::Observation {
            status: crate::cli_auth::Status::SignedIn,
            cli: "claude".into(),
            host: "local".into(),
            target: HerdrTarget::tui("t"),
            context: "c".into(),
            context_id: id.into(),
            executable: Some("/bin/claude".into()),
            observed_ms: 1,
            method: "m".into(),
            reason: "r".into(),
            login_command: "l".into(),
            alternative: false,
        };
        let mut admissions = AuthenticationAdmissions::default();
        let a = admissions.grant("direct:w:1", observation("a"));
        let b = admissions.grant("direct:w:1", observation("b"));
        let other = admissions.grant("direct:w:2", observation("other"));
        assert_ne!(a, b);
        // Taken in reverse order: each consumes its own, never the first waiting.
        assert_eq!(admissions.take("direct:w:1", b).unwrap().context_id, "b");
        assert!(admissions.take("direct:w:1", b).is_none(), "one use each");
        assert!(admissions.take("direct:w:2", a).is_none(), "another key");
        assert_eq!(admissions.take("direct:w:1", a).unwrap().context_id, "a");
        assert!(admissions.take("direct:w:1", a).is_none());
        // A finished dispatch releases only what it was granted, and only if
        // nothing took it.
        let c = admissions.grant("direct:w:1", observation("c"));
        let d = admissions.grant("direct:w:1", observation("d"));
        admissions.release("direct:w:1", c);
        assert!(admissions.take("direct:w:1", c).is_none());
        assert_eq!(admissions.take("direct:w:1", d).unwrap().context_id, "d");
        admissions.release("direct:w:1", d);
        assert!(admissions.take("direct:w:1", d).is_none());
        assert!(admissions.take("direct:w:2", other).is_some());
        assert!(admissions.is_empty());
    }
    #[tokio::test]
    async fn a_poisoned_admissions_mutex_does_not_panic_the_taker() {
        let dir = tempfile::tempdir().unwrap();
        let (h, workstream, settings) =
            authentication_hub(dir.path(), r#"{"loggedIn":true,"authMethod":"claude.ai"}"#);
        let scope = format!("direct:{workstream}");
        // Poison the mutex the way a panicking holder would.
        std::thread::scope(|threads| {
            let _ = threads
                .spawn(|| {
                    let _held = h.authentication_admissions.lock().unwrap();
                    panic!("poison the admissions mutex");
                })
                .join();
        });
        assert!(h.authentication_admissions.is_poisoned());
        // A task with no permit is refused with the usual error, not a panic.
        let error = ADMISSION_TOKEN
            .scope(1, async {
                h.take_authentication_admission(&scope, &settings)
            })
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("preview it first"),
            "{error:#}"
        );
    }
    #[tokio::test]
    async fn overlapping_dispatches_each_consume_the_admission_granted_to_them() {
        let dir = tempfile::tempdir().unwrap();
        let (h, workstream, settings) =
            authentication_hub(dir.path(), r#"{"loggedIn":true,"authMethod":"claude.ai"}"#);
        let scope = format!("direct:{workstream}");
        let key = Hub::authentication_key(&scope, &settings);
        let executable = dir.path().join("claude");
        let observation = |id: &str| crate::cli_auth::Observation {
            status: crate::cli_auth::Status::SignedIn,
            cli: "claude".into(),
            host: LOCAL_HOST.into(),
            target: h.herdr.target(),
            context: "c".into(),
            context_id: id.into(),
            executable: Some(executable.to_string_lossy().into_owned()),
            observed_ms: crate::state::now_ms(),
            method: "m".into(),
            reason: "r".into(),
            login_command: "l".into(),
            alternative: false,
        };
        let (a, b) = {
            let mut admissions = h.authentication_admissions.lock().unwrap();
            (
                admissions.grant(&key, observation("a")),
                admissions.grant(&key, observation("b")),
            )
        };
        // The later grant dispatches first and takes its own, not waiting[0].
        ADMISSION_TOKEN
            .scope(b, async {
                h.take_authentication_admission(&scope, &settings)
            })
            .await
            .unwrap();
        {
            let admissions = h.authentication_admissions.lock().unwrap();
            let left = &admissions.waiting[&key];
            assert_eq!(left.len(), 1);
            assert_eq!(left[0].0, a, "the first launch's admission is untouched");
        }
        // The token b already used cannot take a's admission.
        assert!(ADMISSION_TOKEN
            .scope(b, async {
                h.take_authentication_admission(&scope, &settings)
            })
            .await
            .is_err());
        ADMISSION_TOKEN
            .scope(a, async {
                h.take_authentication_admission(&scope, &settings)
            })
            .await
            .unwrap();
        assert!(h.authentication_admissions.lock().unwrap().is_empty());
    }
    #[test]
    fn dropping_an_admission_guard_tolerates_a_poisoned_mutex() {
        let admissions = Mutex::new(AuthenticationAdmissions::default());
        let observation = crate::cli_auth::Observation {
            status: crate::cli_auth::Status::SignedIn,
            cli: "claude".into(),
            host: "local".into(),
            target: HerdrTarget::tui("t"),
            context: "c".into(),
            context_id: "a".into(),
            executable: Some("/bin/claude".into()),
            observed_ms: 1,
            method: "m".into(),
            reason: "r".into(),
            login_command: "l".into(),
            alternative: false,
        };
        let token = admissions.lock().unwrap().grant("k", observation);
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = admissions.lock().unwrap();
            panic!("poison the admissions mutex");
        }));
        assert!(poisoned.is_err() && admissions.is_poisoned());
        // Dropping the guard must neither panic nor leave the grant behind.
        drop(AuthenticationAdmissionGuard {
            admissions: &admissions,
            key: "k".into(),
            token,
        });
        assert!(admissions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty());
    }
    #[tokio::test]
    async fn authentication_confirmation_is_one_use_and_checks_changed_preview() {
        let dir = tempfile::tempdir().unwrap();
        let (h, workstream, _) = authentication_hub(dir.path(), "unparseable owned fixture");
        let id = match h.handle(direct_auth_request(&workstream, dir.path())).await {
            Response::AuthenticationRequired {
                confirmation_id: Some(id),
                ..
            } => id,
            other => panic!("unexpected response {other:?}"),
        };
        h.store.lock().unwrap().data.launch_defaults.instructions = "changed after preview".into();
        let changed = serde_json::to_value(
            h.handle(Request::ConfirmAuthentication {
                confirmation_id: id,
            })
            .await,
        )
        .unwrap();
        assert_eq!(changed["ok"], false);
        assert!(h.store.lock().unwrap().data.runs.is_empty());
        let id = match h.handle(direct_auth_request(&workstream, dir.path())).await {
            Response::AuthenticationRequired {
                confirmation_id: Some(id),
                ..
            } => id,
            other => panic!("unexpected response {other:?}"),
        };
        let first = serde_json::to_value(
            h.handle(Request::ConfirmAuthentication {
                confirmation_id: id.clone(),
            })
            .await,
        )
        .unwrap();
        assert_eq!(first["ok"], true);
        let second = serde_json::to_value(
            h.handle(Request::ConfirmAuthentication {
                confirmation_id: id,
            })
            .await,
        )
        .unwrap();
        assert_eq!(first, second);
        assert_eq!(h.store.lock().unwrap().data.runs.len(), 1);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if h.store.lock().unwrap().data.runs[0].status == RunStatus::Failed {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn doctor_operation_uses_captured_selection_even_if_changed_before_first_poll() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("unexpected-probe");
        let executable = dir.path().join("must-not-run");
        std::fs::write(
            &executable,
            format!(
                "#!/bin/sh\nprintf probe > '{}'; exit 93\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut h = hub(dir.path());
        Arc::get_mut(&mut h).unwrap().herdr =
            HerdrClient::new(executable.to_str().unwrap(), "none")
                .with_path(dir.path().to_str().unwrap().into());
        let original: crate::herdr::HerdrTarget = serde_json::from_value(serde_json::json!({"backend":"core","session":"captured-unsupported","socket":null,"machine":null})).unwrap();
        h.store.lock().unwrap().data.local_herdr_target = Some(original.clone());
        let revision = h.settings.lock().unwrap().document.revision;
        let (target, checkouts) = h.diagnostic_inputs(LOCAL_HOST).unwrap();
        let operation = h.diagnostics(LOCAL_HOST, target, checkouts, revision);
        // An async operation has not been polled yet: reproduce the exact
        // capture-to-first-poll seam without clocks or scheduling assumptions.
        h.store.lock().unwrap().data.local_herdr_target = Some(h.herdr.target());
        let report = operation.await.unwrap();
        assert_eq!(report.checks.len(), 1);
        assert_eq!(report.checks[0].target.as_ref(), Some(&original));
        assert_eq!(report.checks[0].host, LOCAL_HOST);
        assert_eq!(report.checks[0].outcome, crate::doctor::Outcome::Fail);
        assert!(report.checks[0].detail.contains("unsupported"));
        assert!(
            !marker.exists(),
            "newer supported selection must not be probed"
        );
    }

    #[tokio::test]
    async fn doctor_timeout_retains_request_start_target_after_stored_selection_changes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("version-started");
        let executable = dir.path().join("owned-herdr");
        // Only this owned Herdr --version call waits. Refusal stubs keep
        // CLI version/auth lookups from falling through to installed alternatives.
        for cli in ["claude", "codex", "opencode"] {
            let stub = dir.path().join(cli);
            std::fs::write(&stub, "#!/bin/sh\nexit 93\n").unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::write(&executable, format!("#!/bin/sh\nif [ \"$1\" = --version ]; then printf started > '{}'; exec /bin/sleep 10; fi\nexit 93\n", marker.display())).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut h = hub(dir.path());
        Arc::get_mut(&mut h).unwrap().herdr =
            HerdrClient::new(executable.to_str().unwrap(), "none")
                .with_path(dir.path().to_str().unwrap().into());
        let original = h
            .store
            .lock()
            .unwrap()
            .data
            .local_herdr_target
            .clone()
            .unwrap();
        let running = {
            let h = h.clone();
            tokio::spawn(async move {
                // The probe must start before this runs out, so it is generous;
                // the probe itself sleeps far longer.
                h.diagnostics_with_timeout(LOCAL_HOST, Duration::from_secs(4))
                    .await
                    .unwrap()
            })
        };
        tokio::time::timeout(Duration::from_secs(30), async {
            while !marker.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("owned version probe started under the original target");
        let replacement = crate::herdr::HerdrTarget::tui("replacement-after-request-start");
        h.store.lock().unwrap().data.local_herdr_target = Some(replacement.clone());
        let report = running.await.unwrap();
        assert_eq!(report.checks.len(), 1);
        let check = &report.checks[0];
        assert_eq!(check.host, LOCAL_HOST);
        assert_eq!(check.target.as_ref(), Some(&original));
        assert_eq!(
            check.context,
            "configured host route; request-start target snapshot"
        );
        assert!(check.method.contains("Existing configured host route"));
        assert!(check.detail.contains("timed out"));
        assert!(check.observed_ms > 0);
        assert_eq!(check.outcome, crate::doctor::Outcome::UnableToDetermine);
        assert!(!check.ok);
        assert_eq!(report.totals.unable_to_determine, 1);
        assert_eq!(
            h.store.lock().unwrap().data.local_herdr_target,
            Some(replacement)
        );
    }

    #[test]
    fn auto_close_minimum_grace_uses_monotonic_time_and_new_grace_resets_it() {
        let dir = tempfile::tempdir().unwrap();
        let h = hub(dir.path());
        let mut run = {
            let mut store = h.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let w = store.create_workstream(&p.id, "W").unwrap();
            store.create_run(&w.id, "codex", "/tmp", "none").unwrap()
        };
        run.auto_close.phase = crate::auto_close::Phase::Grace;
        run.auto_close.started_ms = Some(1);
        run.auto_close.deadline_ms = Some(2);
        assert!(
            !h.auto_close_grace_due(&run),
            "Expired wall-clock timestamp cannot cause early input"
        );
        h.auto_close_graces
            .lock()
            .unwrap()
            .get_mut(&run.id)
            .unwrap()
            .1 =
            tokio::time::Instant::now() - Duration::from_millis(crate::auto_close::GRACE_MS + 1);
        assert!(h.auto_close_grace_due(&run));
        run.auto_close.started_ms = Some(3);
        assert!(
            !h.auto_close_grace_due(&run),
            "Replacement grace must receive a full new monotonic interval"
        );
    }
    #[tokio::test]
    async fn auto_close_reads_answer_hash_from_original_authority_and_refuses_retargeting() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("issues")).unwrap();
        std::fs::write(dir.path().join("map.md"), "# Synthetic auto-close map\n").unwrap();
        let ticket_path = dir.path().join("issues/01-fixture.md");
        let original = "# Synthetic ticket\nType: build\nStatus: open\n";
        std::fs::write(&ticket_path, original).unwrap();
        let h = hub(dir.path());
        let (project, workstream) = {
            let mut store = h.store.lock().unwrap();
            let p = store.create_project("Synthetic auto-close").unwrap();
            let w = store.create_workstream(&p.id, "Fixture").unwrap();
            store.data.projects[0]
                .checkouts
                .insert(LOCAL_HOST.into(), dir.path().to_string_lossy().into());
            store.save().unwrap();
            (p.id, w.id)
        };
        let map = h
            .register_map(None, &project, LOCAL_HOST, "map.md", Some(&workstream))
            .await
            .unwrap();
        let run = {
            let mut store = h.store.lock().unwrap();
            let preview = crate::planning::preview(
                &store.data,
                &crate::planning::SourceRequest::Map {
                    map_id: map.id.clone(),
                    ticket: 1,
                },
                &Default::default(),
                "none",
            )
            .unwrap();
            store
                .create_source_run("auto-close-fixture", &preview, "none")
                .unwrap()
                .0
        };
        let open = h.auto_close_ticket(&run).await.unwrap().unwrap();
        assert_eq!(open.status, "open");
        assert!(!open.has_answer);
        std::fs::write(
            &ticket_path,
            original.replace("Status: open", "Status: resolved")
                + "\n## Answer\nSynthetic result verified.\n",
        )
        .unwrap();
        let resolved = h.auto_close_ticket(&run).await.unwrap().unwrap();
        assert_eq!(resolved.status, "resolved");
        assert!(resolved.has_answer);
        assert_ne!(open.content_hash, resolved.content_hash);
        assert!(resolved.content_hash.starts_with("sha256:"));
        assert!(Hub::auto_close_evidence_current(
            &h.store.lock().unwrap().data,
            &resolved
        ));
        std::fs::write(&ticket_path, "# Synthetic ticket\nType: build\nStatus: resolved\nReview before close: yes\n\n## Answer\nChanged result.\n").unwrap();
        let changed = h.auto_close_ticket(&run).await.unwrap().unwrap();
        assert!(changed.review_before_close);
        assert_ne!(resolved.content_hash, changed.content_hash);
        assert!(
            !Hub::auto_close_evidence_current(&h.store.lock().unwrap().data, &resolved),
            "Old accepted bytes cannot authorize current close"
        );
        std::fs::remove_file(&ticket_path).unwrap();
        assert!(
            h.auto_close_ticket(&run).await.is_err(),
            "Missing source ticket cannot establish eligibility"
        );
        std::fs::write(&ticket_path, "# Synthetic ticket\nType: build\nStatus: resolved\n\n## Answer\nRestored verified result.\n").unwrap();
        assert!(h.auto_close_ticket(&run).await.is_ok());
        std::fs::write(dir.path().join("other-map.md"), "# Retargeted source\n").unwrap();
        std::fs::rename(
            dir.path().join("map.md"),
            dir.path().join("original-map.md"),
        )
        .unwrap();
        symlink("other-map.md", dir.path().join("map.md")).unwrap();
        assert!(
            h.auto_close_ticket(&run).await.is_err(),
            "An alias retarget cannot substitute a different authoritative map"
        );
        assert!(
            h.store.lock().unwrap().data.runs[0]
                .control_actions
                .is_empty(),
            "Evidence reads send no native input"
        );
    }

    #[tokio::test]
    async fn pending_resume_keeps_batch_retry_retrieval_and_delivery_private() {
        use crate::state::{BatchAnswer, BatchQuestionInput, BatchSubmission};
        let dir = tempfile::tempdir().unwrap();
        let h = hub(dir.path());
        let (run_id, view) = {
            let mut s = h.store.lock().unwrap();
            let p = s.create_project("P").unwrap();
            let w = s.create_workstream(&p.id, "W").unwrap();
            let run = s.create_run(&w.id, "claude", "/tmp", "none").unwrap();
            let view = s
                .ask_question_batch(
                    &run.id,
                    "original-batch",
                    vec![
                        BatchQuestionInput {
                            text: "PRIVATE_PRIOR_QUESTION".into(),
                            choices: vec![],
                            recommendation: Some("PRIVATE_RECOMMENDATION".into()),
                        },
                        BatchQuestionInput {
                            text: "Still pending?".into(),
                            choices: vec![],
                            recommendation: None,
                        },
                    ],
                )
                .unwrap();
            s.answer_question_batch(
                &view.batch.id,
                BatchSubmission {
                    request_id: "owner-save".into(),
                    version: 1,
                    answers: vec![BatchAnswer {
                        question_id: view.questions[0].id.clone(),
                        answer: "PRIVATE_PRIOR_ANSWER".into(),
                        note: Some("PRIVATE_PRIOR_NOTE".into()),
                    }],
                    shared_note: Some("PRIVATE_PRIOR_SHARED".into()),
                },
            )
            .unwrap();
            let settings = crate::workflow::EffectiveLaunch {
                agent_kind: Default::default(),
                workstream_id: w.id,
                workflow_id: String::new(),
                workflow_revision: 0,
                workflow_name: String::new(),
                host: "local".into(),
                cwd: "/tmp".into(),
                cli: "claude".into(),
                model: None,
                instructions: String::new(),
                prompt: String::new(),
                final_prompt: String::new(),
            };
            s.update_run(&run.id, |r| {
                r.status = RunStatus::Launching;
                r.exited_ms = None;
                r.pane_id = Some("provisional-pane".into());
                r.terminal_id = Some("provisional-terminal".into());
                r.agent_session = Some("wrong-conversation".into());
                r.continuations.push(crate::continuation::Attempt {
                    request_id: "resume".into(),
                    result_run_id: run.id.clone(),
                    at_ms: 1,
                    preview: crate::continuation::Preview {
                        action: crate::continuation::Action::Resume,
                        run_id: run.id.clone(),
                        settings,
                        target: run.herdr_target.clone().unwrap(),
                        spoke_id: None,
                        exited_ms: Some(1),
                        native_session: None,
                        method: "synthetic pending binding".into(),
                    },
                    previous_pane: Some("original-pane".into()),
                    previous_terminal: Some("original-terminal".into()),
                    confirmed_ms: None,
                    previous_completion_identity: None,
                    previous_completion_outcome: None,
                    previous_completed_ms: None,
                    previous_reported_status: None,
                    previous_reported_ms: None,
                    observed_closed_ms: None,
                });
            })
            .unwrap();
            (run.id, view)
        };
        for status in [RunStatus::Launching, RunStatus::Unknown] {
            h.store
                .lock()
                .unwrap()
                .update_run(&run_id, |r| r.status = status)
                .unwrap();
            let before = h.store.lock().unwrap().data.clone();
            let requests = vec![
                // An exact ask retry can return old answers and receipts too.
                Request::AskQuestionBatch {
                    run_id: run_id.clone(),
                    request_id: "original-batch".into(),
                    questions: view.batch.input.clone(),
                },
                Request::AskQuestionBatch {
                    run_id: run_id.clone(),
                    request_id: "late-new-batch".into(),
                    questions: view.batch.input.clone(),
                },
                Request::GetQuestionBatch {
                    run_id: run_id.clone(),
                    batch_id: view.batch.id.clone(),
                },
                // Batch wakes deliberately reuse these existing per-question paths.
                Request::WaitAnswer {
                    run_id: run_id.clone(),
                    question_id: view.questions[0].id.clone(),
                    wait_ms: 0,
                },
                Request::AckDelivery {
                    run_id: run_id.clone(),
                    question_id: view.questions[0].id.clone(),
                },
            ];
            for request in requests {
                let response = h.handle(request).await;
                assert!(
                    matches!(&response, Response::Err { error, .. } if error.contains("Native resume identity is not yet verified"))
                );
                assert!(!serde_json::to_string(&response)
                    .unwrap()
                    .contains("PRIVATE_"));
                assert_eq!(
                    h.store.lock().unwrap().data,
                    before,
                    "Unbound resume changed prior batch state"
                );
            }
        }
    }

    #[tokio::test]
    async fn scope_archive_admits_only_confirmed_nonlaunch_without_any_pane_identity() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = hub(dir.path());
        Arc::get_mut(&mut h).unwrap().herdr = HerdrClient::new(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/fake-herdr.sh")
                .to_str()
                .unwrap(),
            "demo",
        );
        let (scope, run_id) = {
            let mut s = h.store.lock().unwrap();
            s.data.local_herdr_target = Some(h.herdr.target());
            let p = s.create_project("P").unwrap();
            let w = s.create_workstream(&p.id, "W").unwrap();
            let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
            s.update_run(&r.id, |r| r.status = RunStatus::Failed)
                .unwrap();
            (crate::lifecycle::Scope::Project(p.id), r.id)
        };
        let blockers = h.set_scope_archived(&scope, true, true).await.unwrap();
        assert_eq!(blockers.len(), 1);
        assert_eq!(blockers[0].run_id, run_id);
        assert!(h.store.lock().unwrap().data.runs[0].archived_ms.is_none());
        h.store
            .lock()
            .unwrap()
            .update_run(&run_id, |r| r.no_herdr_launch_attempt = true)
            .unwrap();
        assert!(h
            .set_scope_archived(&scope, true, true)
            .await
            .unwrap()
            .is_empty());
        assert!(h.store.lock().unwrap().data.runs[0].archived_ms.is_some());
        h.set_scope_archived(&scope, false, false).await.unwrap();
        {
            let mut s = h.store.lock().unwrap();
            s.update_run(&run_id, |r| {
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("term_a".into());
            })
            .unwrap();
        }
        assert!(!h
            .set_scope_archived(&scope, true, true)
            .await
            .unwrap()
            .is_empty());
        assert!(h.store.lock().unwrap().data.runs[0].archived_ms.is_none());
        {
            let mut s = h.store.lock().unwrap();
            s.update_run(&run_id, |r| {
                r.status = RunStatus::Unknown;
                r.pane_id = None;
                r.terminal_id = None;
            })
            .unwrap();
        }
        assert!(!h
            .set_scope_archived(&scope, true, true)
            .await
            .unwrap()
            .is_empty());
        assert!(h.store.lock().unwrap().data.runs[0].archived_ms.is_none());
    }

    #[tokio::test]
    async fn a_shared_map_observation_gate_outlives_every_observer_but_the_last() {
        // F2b #32: dropping one of several observers must not retire the gate,
        // or a later observer would get a second gate and overlap with them.
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let first = hub.observation_lock("shared");
        let second = hub.observation_lock("shared");
        let third = hub.observation_lock("shared");
        assert_eq!(hub.source_observations.lock().unwrap().len(), 1);
        drop(second);
        assert_eq!(hub.source_observations.lock().unwrap().len(), 1);
        let fourth = hub.observation_lock("shared");
        assert!(Arc::ptr_eq(
            first.gate.as_ref().unwrap(),
            fourth.gate.as_ref().unwrap()
        ));
        let held = first.lock().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), fourth.lock())
                .await
                .is_err(),
            "a later observer overlapped the holder"
        );
        drop(held);
        drop((first, third, fourth));
        assert!(hub.source_observations.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn map_observation_entries_expire_after_reused_and_cancelled_registrations() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        std::fs::create_dir(dir.path().join("issues")).unwrap();
        let path = dir.path().join("map.md");
        std::fs::write(&path, "# Map\n").unwrap();
        let path = path.canonicalize().unwrap();
        let checkout = path.parent().unwrap().to_str().unwrap();
        let project = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            store
                .configure_project(
                    &p.id,
                    Some(LOCAL_HOST.into()),
                    [(LOCAL_HOST.into(), checkout.into())].into(),
                )
                .unwrap();
            p.id
        };
        let map = hub
            .register_map(None, &project, LOCAL_HOST, "map.md", None)
            .await
            .unwrap();
        let initial = hub.source_observations.lock().unwrap().len();
        for _ in 0..3 {
            let existing = hub
                .register_map_checked(
                    None,
                    &project,
                    LOCAL_HOST,
                    "map.md",
                    None,
                    Some((checkout, path.to_str().unwrap())),
                )
                .await
                .unwrap();
            assert_eq!(existing.id, map.id);
        }
        let gate = hub.observation_lock("cancelled-map");
        let held = gate.lock().await;
        {
            let mut waiting = Box::pin(hub.register_map(
                Some("cancelled-map".into()),
                &project,
                LOCAL_HOST,
                "map.md",
                None,
            ));
            std::future::poll_fn(|cx| {
                assert!(std::future::Future::poll(waiting.as_mut(), cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
        }
        drop(held);
        drop(gate);
        assert_eq!(hub.source_observations.lock().unwrap().len(), initial);
    }

    #[tokio::test]
    async fn shared_checkout_artifact_does_not_associate_across_projects() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let folder = dir.path().join(".scratch/effort");
        std::fs::create_dir_all(folder.join("issues")).unwrap();
        let relative = ".scratch/effort/map.md";
        let path = dir.path().join(relative);
        std::fs::write(&path, "# Map\n").unwrap();
        let path = path.canonicalize().unwrap();
        let canonical = dir.path().canonicalize().unwrap();
        let checkout = canonical.to_str().unwrap();
        let (owner, other, artifact) = {
            let mut store = hub.store.lock().unwrap();
            let owner = store.create_project("Owner").unwrap();
            let other = store.create_project("Other").unwrap();
            for project in [&owner, &other] {
                store
                    .configure_project(
                        &project.id,
                        Some(LOCAL_HOST.into()),
                        [(LOCAL_HOST.into(), checkout.into())].into(),
                    )
                    .unwrap();
            }
            let artifact = store
                .attach_artifact(
                    crate::artifacts::AttachmentScope::Project(other.id.clone()),
                    Some(crate::artifacts::ArtifactReference::File {
                        host: LOCAL_HOST.into(),
                        path: path.to_string_lossy().into(),
                    }),
                    None,
                    None,
                    "Map",
                )
                .unwrap();
            (owner.id, other.id, artifact.id)
        };
        hub.register_map(None, &owner, LOCAL_HOST, relative, None)
            .await
            .unwrap();
        let Response::Artifacts {
            map_associations, ..
        } = hub.artifact_response()
        else {
            panic!("missing artifact response");
        };
        let associated = map_associations.get(&artifact).and_then(|m| m.get(&other));
        let registration = hub
            .register_artifact_map(&artifact, &other, checkout, relative)
            .await;
        assert!(
            associated.is_none()
                && matches!(&registration, Err(error) if error.to_string().contains("already registered")),
            "cross-project association {associated:?}, registration {registration:?}"
        );
    }

    #[tokio::test]
    async fn artifact_map_associations_require_current_checkout_session_and_valid_source_snapshot()
    {
        let dir = tempfile::tempdir().unwrap();
        let h = hub(dir.path());
        let folder = dir.path().join(".scratch/effort");
        std::fs::create_dir_all(folder.join("issues")).unwrap();
        let path = folder.join("map.md");
        std::fs::write(&path, "# A map\n").unwrap();
        let (project, artifact) = {
            let mut s = h.store.lock().unwrap();
            let p = s.create_project("P").unwrap();
            s.data
                .projects
                .iter_mut()
                .find(|x| x.id == p.id)
                .unwrap()
                .checkouts
                .insert(LOCAL_HOST.into(), dir.path().to_string_lossy().into());
            let a = s
                .attach_artifact(
                    crate::artifacts::AttachmentScope::Project(p.id.clone()),
                    Some(crate::artifacts::ArtifactReference::File {
                        host: LOCAL_HOST.into(),
                        path: path.to_string_lossy().into(),
                    }),
                    None,
                    None,
                    "Map",
                )
                .unwrap();
            (p.id, a.id)
        };
        let map = h
            .register_map(None, &project, LOCAL_HOST, ".scratch/effort/map.md", None)
            .await
            .unwrap();
        let second = dir.path().join(".scratch/other");
        std::fs::create_dir_all(second.join("issues")).unwrap();
        std::fs::write(second.join("map.md"), "# Second map\n").unwrap();
        let other = h
            .register_map(None, &project, LOCAL_HOST, ".scratch/other/map.md", None)
            .await
            .unwrap();
        let other_path = other.location_binding.unwrap();
        let association = || {
            let Response::Artifacts {
                map_associations, ..
            } = h.artifact_response()
            else {
                panic!("wrong response")
            };
            map_associations
                .get(&artifact)
                .and_then(|m| m.get(&project))
                .cloned()
        };
        assert_eq!(association(), Some(map.id.clone()));
        let mutate = |edit: &dyn Fn(&mut crate::planning::TrackedMap)| {
            let mut store = h.store.lock().unwrap();
            let record = store
                .data
                .planning
                .maps
                .iter_mut()
                .find(|r| r.id == map.id)
                .unwrap();
            *record = map.clone();
            edit(record);
        };
        mutate(&|record| record.location_binding = Some(other_path.clone()));
        assert_eq!(association(), None, "different canonical source binding");
        mutate(&|record| record.snapshot.as_mut().unwrap().location = other_path.clone());
        assert_eq!(association(), None, "snapshot from a different file");
        mutate(&|record| record.snapshot = None);
        assert_eq!(association(), None, "missing snapshot");
        mutate(&|_| {});
        {
            let mut s = h.store.lock().unwrap();
            s.data
                .projects
                .iter_mut()
                .find(|x| x.id == project)
                .unwrap()
                .checkouts
                .insert(LOCAL_HOST.into(), "/another-checkout".into());
        }
        assert_eq!(association(), None);
        {
            let mut s = h.store.lock().unwrap();
            s.data
                .projects
                .iter_mut()
                .find(|x| x.id == project)
                .unwrap()
                .checkouts
                .insert(LOCAL_HOST.into(), dir.path().to_string_lossy().into());
            s.data
                .planning
                .maps
                .iter_mut()
                .find(|m| m.id == map.id)
                .unwrap()
                .source
                .herdr_session = "another-session".into();
        }
        assert_eq!(association(), None);
        {
            let mut s = h.store.lock().unwrap();
            let m = s
                .data
                .planning
                .maps
                .iter_mut()
                .find(|m| m.id == map.id)
                .unwrap();
            m.source.herdr_session = "none".into();
            m.unavailable = Some("source could not be validated".into());
        }
        assert_eq!(association(), None);
    }

    fn unsent_workflow(hub: &Hub) -> String {
        let mut store = hub.store.lock().unwrap();
        let p = store.create_project("P").unwrap();
        let ws = store.create_workstream(&p.id, "W").unwrap();
        let run = store.create_run(&ws.id, "claude", "/tmp", "none").unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.launch = Some(crate::workflow::EffectiveLaunch {
                    agent_kind: Default::default(),
                    workstream_id: ws.id,
                    workflow_id: "frozen".into(),
                    workflow_revision: 1,
                    workflow_name: "F".into(),
                    host: LOCAL_HOST.into(),
                    cwd: r.cwd.clone(),
                    cli: r.cli.clone(),
                    model: None,
                    instructions: String::new(),
                    prompt: "task".into(),
                    final_prompt: "task".into(),
                });
            })
            .unwrap();
        run.id
    }

    #[tokio::test]
    async fn persisted_workflow_with_terminal_controls_is_not_submitted() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let id = unsent_workflow(&hub);
        hub.set(&id, |run| {
            run.launch.as_mut().unwrap().final_prompt.push('\x1b')
        });
        hub.submit_workflow_prompt_before(&id, tokio::time::Instant::now())
            .await;
        let run = hub.recorded_run(&id).unwrap();
        assert!(
            run.detail.contains("contains a control character"),
            "{}",
            run.detail
        );
        assert!(run.launch_prompt_outcome.is_none());
    }

    #[tokio::test]
    async fn remote_workflow_prompt_does_not_wait_for_local_interaction_gate() {
        let dir = tempfile::tempdir().unwrap();
        let h = hub(dir.path());
        let id = unsent_workflow(&h);
        h.set(&id, |r| r.host = "unconfigured-remote".into());
        let _local_input = h.interactions.lock().await;
        tokio::time::timeout(
            Duration::from_millis(300),
            h.submit_workflow_prompt_before(&id, tokio::time::Instant::now()),
        )
        .await
        .expect("remote workflow queued behind local input");
        assert!(h
            .recorded_run(&id)
            .unwrap()
            .detail
            .contains("endpoint unavailable"));
    }

    #[tokio::test]
    async fn first_prompt_timeout_without_conversation_does_not_offer_restart() {
        let dir = tempfile::tempdir().unwrap();
        let h = hub(dir.path());
        let id = unsent_workflow(&h);
        h.submit_workflow_prompt_before(&id, tokio::time::Instant::now())
            .await;
        let run = h.recorded_run(&id).unwrap();
        assert!(run.detail.contains("deadline"));
        assert!(!run.detail.contains("restart"), "{}", run.detail);
        assert!(run.detail.contains("no recorded agent conversation"));
    }

    #[tokio::test]
    async fn first_prompt_declined_resume_and_endpoint_are_diagnosed() {
        let dir = tempfile::tempdir().unwrap();
        let h = hub(dir.path());
        let id = unsent_workflow(&h);
        h.resume_first_prompt(&id);
        assert!(h
            .recorded_run(&id)
            .unwrap()
            .detail
            .contains("no recorded agent conversation"));
        h.set(&id, |r| {
            r.agent_session = Some("recorded".into());
            r.host = "unconfigured".into();
            r.detail.clear();
        });
        h.resume_first_prompt(&id);
        assert!(h
            .recorded_run(&id)
            .unwrap()
            .detail
            .starts_with("Workflow prompt was not sent:"));
        h.set(&id, |r| r.detail.clear());
        h.submit_workflow_prompt_before(&id, tokio::time::Instant::now())
            .await;
        assert!(h
            .recorded_run(&id)
            .unwrap()
            .detail
            .starts_with("Workflow prompt was not sent:"));
        assert!(h.recorded_run(&id).unwrap().launch_prompt_outcome.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn first_prompt_recovery_coalesces_tasks_and_releases_admission() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let id = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let ws = store.create_workstream(&p.id, "W").unwrap();
            let run = store
                .create_run(&ws.id, "claude", "/synthetic", "none")
                .unwrap();
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.agent_session = Some("recorded".into());
                    r.launch = Some(crate::workflow::EffectiveLaunch {
                        agent_kind: Default::default(),
                        workstream_id: ws.id,
                        workflow_id: "frozen".into(),
                        workflow_revision: 1,
                        workflow_name: "F".into(),
                        host: LOCAL_HOST.into(),
                        cwd: r.cwd.clone(),
                        cli: r.cli.clone(),
                        model: None,
                        instructions: String::new(),
                        prompt: "exact task".into(),
                        final_prompt: "exact task".into(),
                    });
                })
                .unwrap();
            run.id
        };
        // Startup and reconciliation can request the same recovery without
        // creating a queue of readiness tasks or authorizing more input.
        hub.resume_first_prompt(&id);
        hub.resume_first_prompt(&id);
        assert_eq!(Arc::strong_count(&hub), 2, "duplicate readiness task");
        assert_eq!(hub.resuming_prompts.lock().unwrap().len(), 1);
        hub.set(&id, |r| r.status = RunStatus::Failed);
        tokio::task::yield_now().await;
        assert_eq!(
            Arc::strong_count(&hub),
            1,
            "readiness task retained the hub after exit"
        );
        assert!(hub.resuming_prompts.lock().unwrap().is_empty());
        hub.resume_first_prompt(&id);
        assert!(hub.resuming_prompts.lock().unwrap().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn first_prompt_deadline_withholds_late_readiness_then_guarded_restart_sends_once() {
        use std::os::unix::fs::PermissionsExt;
        for gate in ["interaction", "probe"] {
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("herdr");
            let release = dir.path().join("release");
            let observed = dir.path().join("observed");
            let calls = dir.path().join("calls");
            let prompt_observed = dir.path().join("prompt-observed");
            let prompt_release = dir.path().join("prompt-release");
            std::fs::write(&script, format!(r#"#!/bin/sh
if [ "$3 $4" = 'api snapshot' ]; then
 touch '{}'
 while [ ! -f '{}' ]; do sleep 0.01; done
 printf '%s\n' '{{"panes":[{{"pane_id":"w1:p9","terminal_id":"term","workspace_id":"w1","agent":"claude","agent_session":"recorded","agent_status":"idle"}}]}}'
else
 printf '%s\n' "$3 $4" >> '{}'
 touch '{}'
 while [ ! -f '{}' ]; do sleep 0.01; done
 printf '%s\n' '{{"result":{{}}}}'
fi
"#, observed.display(), release.display(), calls.display(), prompt_observed.display(), prompt_release.display())).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut h = hub(dir.path());
            Arc::get_mut(&mut h).unwrap().herdr = HerdrClient::fixture_script(&script, "none");
            let id = {
                let mut store = h.store.lock().unwrap();
                let p = store.create_project("P").unwrap();
                let ws = store.create_workstream(&p.id, "W").unwrap();
                let run = store
                    .create_run(&ws.id, "claude", "/synthetic", "none")
                    .unwrap();
                store
                    .update_run(&run.id, |r| {
                        r.status = RunStatus::Running;
                        r.agent_session = Some("recorded".into());
                        r.launch = Some(crate::workflow::EffectiveLaunch {
                            agent_kind: Default::default(),
                            workstream_id: ws.id,
                            workflow_id: "frozen".into(),
                            workflow_revision: 1,
                            workflow_name: "F".into(),
                            host: LOCAL_HOST.into(),
                            cwd: r.cwd.clone(),
                            cli: r.cli.clone(),
                            model: None,
                            instructions: String::new(),
                            prompt: "exact task".into(),
                            final_prompt: "exact task".into(),
                        });
                    })
                    .unwrap();
                run.id
            };
            h.set(&id, |r| {
                r.pane_id = Some("w1:p9".into());
                r.terminal_id = Some("term".into());
            });
            let guard = if gate == "interaction" {
                std::fs::write(&release, "ready").unwrap();
                Some(h.interactions.lock().await)
            } else {
                None
            };
            let deadline = tokio::time::Instant::now() + Duration::from_millis(10);
            let worker_h = h.clone();
            let worker_id = id.clone();
            let task = tokio::spawn(async move {
                worker_h
                    .submit_workflow_prompt_before(&worker_id, deadline)
                    .await;
            });
            tokio::task::yield_now().await;
            if gate == "probe" {
                tokio::time::timeout(Duration::from_secs(30), async {
                    while !observed.exists() {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                })
                .await
                .unwrap();
            }
            tokio::time::sleep_until(deadline).await;
            std::fs::write(&release, "ready").unwrap();
            drop(guard);
            task.await.unwrap();
            assert!(
                h.recorded_run(&id).unwrap().launch_prompt_outcome.is_none(),
                "{gate}"
            );
            assert!(
                h.recorded_run(&id).unwrap().detail.contains("deadline"),
                "{gate}"
            );
            assert!(
                !calls.exists(),
                "late verified readiness must not send input"
            );
            // Documented recovery: ready the pane, then restart for the same
            // guarded durable task; never manually enter the displayed task.
            let mut restarted = hub(dir.path());
            Arc::get_mut(&mut restarted).unwrap().herdr =
                HerdrClient::fixture_script(&script, "none");
            restarted.resume_first_prompt(&id);
            tokio::time::timeout(Duration::from_secs(30), async {
                while !prompt_observed.exists() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
            let sending_bytes = std::fs::read(dir.path().join("state.json")).unwrap();
            let sending: crate::state::StateData = serde_json::from_slice(&sending_bytes).unwrap();
            let row = sending.runs.iter().find(|r| r.id == id).unwrap();
            assert_eq!(row.launch_prompt_outcome, Some(InputOutcome::Sending));
            assert!(
                !row.detail.contains("restart"),
                "Sending must retire timeout instructions durably"
            );
            assert!(!row.detail.contains("was not sent"));
            // This exact durable Sending snapshot is what a killed hub leaves.
            // Reopening it must show unknown delivery without stale guidance or replay.
            let interrupted_dir = tempfile::tempdir().unwrap();
            std::fs::write(interrupted_dir.path().join("state.json"), sending_bytes).unwrap();
            let interrupted = hub(interrupted_dir.path());
            let row = interrupted.recorded_run(&id).unwrap();
            assert_eq!(
                row.launch_prompt_outcome,
                Some(InputOutcome::DeliveryUnknown)
            );
            assert!(!row.detail.contains("restart"));
            interrupted.resume_first_prompt(&id);
            assert!(interrupted.resuming_prompts.lock().unwrap().is_empty());
            std::fs::write(&prompt_release, "reply").unwrap();
            tokio::time::timeout(Duration::from_secs(30), async {
                while restarted.recorded_run(&id).unwrap().launch_prompt_outcome
                    != Some(InputOutcome::Submitted)
                {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
            let mut again = hub(dir.path());
            Arc::get_mut(&mut again).unwrap().herdr = HerdrClient::fixture_script(&script, "none");
            assert!(
                !again.recorded_run(&id).unwrap().detail.contains("restart"),
                "Submitted must not retain timeout instructions"
            );
            again.resume_first_prompt(&id);
            assert!(
                again.resuming_prompts.lock().unwrap().is_empty(),
                "Submitted prompt admitted another recovery task"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
        }
    }

    #[tokio::test]
    async fn move_requests_reorder_within_a_bucket_and_overview_lists_by_rank() {
        use crate::state::Direction;
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (a, b, c, w1, w2) = {
            let mut s = hub.store.lock().unwrap();
            let a = s.create_project("A").unwrap().id;
            let b = s.create_project("B").unwrap().id;
            let c = s.create_project("C").unwrap().id;
            s.set_project_priority(&c, Priority::Now).unwrap();
            let w1 = s.create_workstream(&a, "w1").unwrap().id;
            let w2 = s.create_workstream(&a, "w2").unwrap().id;
            (a, b, c, w1, w2)
        };
        let names = |r: Response| match r {
            Response::Overview {
                projects,
                workstreams,
                ..
            } => (
                projects.into_iter().map(|p| p.name).collect::<Vec<_>>(),
                workstreams.into_iter().map(|w| w.name).collect::<Vec<_>>(),
            ),
            other => panic!("not an overview: {other:?}"),
        };
        let (projects, workstreams) = names(hub.handle(Request::Overview).await);
        assert_eq!(projects, ["C", "A", "B"]);
        assert_eq!(workstreams, ["w1", "w2"]);
        let moved = hub
            .handle(Request::MoveProject {
                project_id: b.clone(),
                direction: Direction::Up,
            })
            .await;
        assert!(matches!(moved, Response::Project { ok: true, .. }));
        let moved = hub
            .handle(Request::MoveWorkstream {
                workstream_id: w2,
                direction: Direction::Up,
            })
            .await;
        assert!(matches!(moved, Response::Workstream { ok: true, .. }));
        let (projects, workstreams) = names(hub.handle(Request::Overview).await);
        assert_eq!(projects, ["C", "B", "A"]);
        assert_eq!(workstreams, ["w2", "w1"]);
        // The edge is a no-op success; a stranger is an error.
        let edge = hub
            .handle(Request::MoveProject {
                project_id: c,
                direction: Direction::Up,
            })
            .await;
        assert!(matches!(edge, Response::Project { ok: true, .. }));
        let unknown = hub
            .handle(Request::MoveWorkstream {
                workstream_id: "missing".into(),
                direction: Direction::Down,
            })
            .await;
        assert!(matches!(unknown, Response::Err { ok: false, .. }));
        let _ = (a, w1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_slow_history_scan_does_not_block_live_owner_requests() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let ws = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            store.create_workstream(&p.id, "W").unwrap().id
        };
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let entered = Mutex::new(Some(entered));
        let blocked = gate.clone();
        hub.history_reader.lock().await.on_scan_for_test(move || {
            if let Some(entered) = entered.lock().unwrap().take() {
                entered.send(()).ok();
            }
            let (lock, notify) = &*blocked;
            drop(
                notify
                    .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(3), |released| {
                        !*released
                    })
                    .unwrap(),
            );
        });
        let started = std::time::Instant::now();
        let reading = hub.clone();
        let history = tokio::spawn(async move {
            reading
                .handle(Request::WorkstreamHistory {
                    workstream_id: ws,
                    cursor: None,
                    report_day: None,
                })
                .await
        });
        tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("history worker did not start")
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "history scan blocked the async runtime"
        );
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), hub.handle(Request::Overview))
                .await
                .unwrap(),
            Response::Overview { ok: true, .. }
        ));
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        assert!(matches!(
            history.await.unwrap(),
            Response::WorkstreamHistory { ok: true, .. }
        ));
    }

    #[tokio::test]
    async fn rejected_map_requests_do_not_retain_observation_locks_or_accept_ambiguous_ids() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        for n in 0..100 {
            assert!(hub.refresh_map(&format!("missing_{n}")).await.is_err());
            assert!(hub
                .register_map(
                    Some(format!("failed_{n}")),
                    "missing-project",
                    "local",
                    "map.md",
                    None
                )
                .await
                .is_err());
        }
        assert!(
            hub.source_observations.lock().unwrap().is_empty(),
            "refused map requests retained locks"
        );
        let project = {
            let mut s = hub.store.lock().unwrap();
            let p = s.create_project("P").unwrap();
            s.configure_project(
                &p.id,
                Some("local".into()),
                [("local".into(), dir.path().to_str().unwrap().into())].into(),
            )
            .unwrap();
            p.id
        };
        std::fs::create_dir(dir.path().join("issues")).unwrap();
        std::fs::write(dir.path().join("map.md"), "# Map\n").unwrap();
        assert!(hub
            .register_map(
                Some("ambiguous:id".into()),
                &project,
                "local",
                "map.md",
                None
            )
            .await
            .is_err());
        assert!(hub.store.lock().unwrap().data.planning.maps.is_empty());
    }

    #[tokio::test]
    async fn overlapping_map_observations_are_ordered_without_blocking_other_maps_or_controls() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (p, w) = {
            let mut s = hub.store.lock().unwrap();
            let p = s.create_project("P").unwrap();
            let w = s.create_workstream(&p.id, "W").unwrap();
            s.configure_project(
                &p.id,
                Some("local".into()),
                [("local".into(), dir.path().to_str().unwrap().into())].into(),
            )
            .unwrap();
            (p.id, w.id)
        };
        for name in ["first", "second"] {
            std::fs::create_dir_all(dir.path().join(name).join("issues")).unwrap();
            std::fs::write(dir.path().join(name).join("map.md"), "# Fixture\n").unwrap();
        }
        let first = hub
            .register_map(None, &p, "local", "first/map.md", Some(&w))
            .await
            .unwrap();
        let second = hub
            .register_map(None, &p, "local", "second/map.md", Some(&w))
            .await
            .unwrap();
        // Hold the same gate used by an in-flight source read through its observation.
        let gate = hub.observation_lock(&first.id);
        let in_flight = gate.lock().await;
        let old = crate::planning::execute_sync(crate::planning::SourceOperation::ReadMap {
            checkout: first.source.checkout.clone(),
            path: first.source.path.clone(),
        })
        .unwrap()
        .snapshot
        .unwrap();
        std::fs::write(
            dir.path().join("first/issues/01-ticket.md"),
            "# New ticket\nType: build\nStatus: open\n",
        )
        .unwrap();
        let task_hub = hub.clone();
        let id = first.id.clone();
        let mut queued = tokio::spawn(async move { task_hub.refresh_map(&id).await });
        assert!(
            tokio::time::timeout(Duration::from_millis(250), &mut queued)
                .await
                .is_err(),
            "refresh bypassed the held observation"
        );
        tokio::time::timeout(Duration::from_secs(1), hub.refresh_map(&second.id))
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), hub.handle(Request::Overview))
            .await
            .unwrap();
        tokio::time::timeout(
            Duration::from_secs(1),
            hub.handle(Request::SetProjectPriority {
                project_id: p,
                priority: Priority::Now,
            }),
        )
        .await
        .unwrap();
        hub.store
            .lock()
            .unwrap()
            .observe_map(&first.id, &first.source, Ok(old))
            .unwrap();
        drop(in_flight);
        let fresh = queued.await.unwrap().unwrap();
        assert!(fresh.unavailable.is_none());
        assert_eq!(fresh.snapshot.as_ref().unwrap().tickets.len(), 1);
        assert!(fresh.retired_numbers.is_empty());
        assert!(hub
            .refresh_map(&first.id)
            .await
            .unwrap()
            .unavailable
            .is_none());
    }

    #[tokio::test]
    async fn saved_answer_scan_shares_busy_snapshots_and_does_not_hold_owner_actions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        let calls = dir.path().join("calls");
        let release = dir.path().join("release");
        let entered = dir.path().join("entered");
        let mut hub = hub(dir.path());
        let mut panes = Vec::new();
        let mut first = String::new();
        {
            let mut s = hub.store.lock().unwrap();
            let p = s.create_project("P").unwrap();
            let w = s.create_workstream(&p.id, "W").unwrap();
            for n in 0..6 {
                let run = s.create_run(&w.id, "claude", "/tmp", "none").unwrap();
                if n == 0 {
                    first = run.id.clone();
                }
                s.update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.agent_session = Some(format!("s{n}"));
                    r.pane_id = Some(format!("p{n}"));
                    r.terminal_id = Some(format!("t{n}"));
                })
                .unwrap();
                let q = s.ask_question(&run.id, "Question", &[]).unwrap();
                s.answer_question(&q.id, "Answer").unwrap();
                s.data
                    .questions
                    .iter_mut()
                    .find(|q2| q2.id == q.id)
                    .unwrap()
                    .answered_ms = Some(0);
                if n >= 4 {
                    s.update_run(&run.id, |r| r.status = RunStatus::Failed)
                        .unwrap();
                }
                panes.push(serde_json::json!({"pane_id":format!("p{n}"),"terminal_id":format!("t{n}"),"agent":"claude","agent_session":format!("s{n}"),"agent_status":"working"}));
            }
        }
        std::fs::write(&bin,format!("#!/bin/sh\necho snapshot >> '{}'\ntouch '{}'\nfor i in $(seq 1 200); do [ -e '{}' ] && break; sleep 0.01; done\nprintf '%s\\n' '{}'\n",calls.display(),entered.display(),release.display(),serde_json::json!({"panes":panes}))).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
        let worker = hub.clone();
        let task = tokio::spawn(async move {
            worker.wake_saved_answers().await;
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while !entered.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let action = tokio::time::timeout(
            Duration::from_millis(100),
            hub.decide_trust(&first, "expired-request", true),
        )
        .await;
        std::fs::write(&release, "").unwrap();
        task.await.unwrap();
        let count = std::fs::read_to_string(&calls).unwrap().lines().count();
        assert!(
            action.is_ok(),
            "busy wake scan held owner action; snapshot calls={count}"
        );
        assert!(action.unwrap().unwrap_err().to_string().contains("expired"));
        assert_eq!(
            count, 1,
            "busy and ineligible saved answers spawned redundant snapshots"
        );
        {
            let mut store = hub.store.lock().unwrap();
            let q = store.ask_question(&first, "Second question", &[]).unwrap();
            store.answer_question(&q.id, "Second answer").unwrap();
            store
                .data
                .questions
                .iter_mut()
                .find(|item| item.id == q.id)
                .unwrap()
                .answered_ms = Some(0);
        }
        panes[0]["agent_status"] = serde_json::json!("idle");
        std::fs::write(&bin,format!("#!/bin/sh\necho \"$3 $4\" >> '{}'\nif [ \"$3 $4\" = 'api snapshot' ]; then printf '%s\\n' '{}'; else echo '{{}}'; fi\n",calls.display(),serde_json::json!({"panes":panes}))).unwrap();
        hub.wake_saved_answers().await;
        assert_eq!(
            hub.store
                .lock()
                .unwrap()
                .data
                .questions
                .iter()
                .filter(|q| q.run_id == first && q.wake_outcome.is_some())
                .count(),
            1,
            "wake at most one saved question per run in one tick"
        );
        assert_eq!(
            std::fs::read_to_string(&calls)
                .unwrap()
                .matches("agent prompt")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn a_silent_remote_does_not_delay_another_hosts_agent_sync() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ssh");
        let log = dir.path().join("calls");
        std::fs::write(
            &script,
            format!(
                r#"#!/usr/bin/env python3
import json,sys,time
from pathlib import Path
target=sys.argv[-2]
for line in sys.stdin:
 request=json.loads(line)
 if target=='slow': time.sleep(10)
 with Path({log:?}).open('a') as out: out.write(target+' '+request['op']+'\n')
 if request['op']=='hello': data={{'protocol':{protocol},'spoke_id':'spoke','herdr_session':'demo','herdr_target':{{'backend':'tui','session':'demo','socket':None,'machine':None}}}}
 else: data={{'events':[],'answer_receipts':[],'next':None}}
 print(json.dumps({{'ok':True,'data':data}}),flush=True)
"#,
                log = log,
                protocol = crate::spoke::PROTOCOL
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut hub = hub(dir.path());
        for (id, target) in [("a-slow", "slow"), ("z-healthy", "healthy")] {
            {
                let mut store = hub.store.lock().unwrap();
                store.upsert_host(id, target).unwrap();
                store
                    .data
                    .hosts
                    .iter_mut()
                    .find(|host| host.id == id)
                    .unwrap()
                    .herdr_target = Some(crate::herdr::HerdrTarget::tui("demo"));
                store.save().unwrap();
            }
            let cfg = crate::host::RemoteConfig {
                id: id.into(),
                target: target.into(),
                ssh_bin: script.to_str().unwrap().into(),
                remote_drover: "unused".into(),
                spoke_socket: None,
            };
            Arc::get_mut(&mut hub)
                .unwrap()
                .remotes
                .get_mut()
                .unwrap()
                .insert(
                    id.into(),
                    Link::new(
                        cfg,
                        Some("spoke".into()),
                        None,
                        Box::new(|_| Ok(())),
                        Box::new(|_| Ok(())),
                    ),
                );
        }
        let worker = tokio::spawn(monitor(hub.clone()));
        let result = // Slack for a loaded machine; a sequential monitor would need >10 s.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if std::fs::read_to_string(&log)
                    .unwrap_or_default()
                    .contains("healthy sync_agents")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        worker.abort();
        let _ = worker.await;
        assert!(result.is_ok(), "a silent host delayed healthy agent sync");
        {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let w = store.create_workstream(&p.id, "W").unwrap();
            let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
            store
                .update_run(&run.id, |r| {
                    r.host = "z-healthy".into();
                    r.spoke_id = Some("spoke".into());
                    r.status = RunStatus::Unknown;
                })
                .unwrap();
        }
        for _ in 0..5 {
            let healthy = hub.remotes.lock().unwrap()["z-healthy"].clone();
            hub.reconcile_host("z-healthy", &healthy).await;
        }
        assert_eq!(
            std::fs::read_to_string(&log)
                .unwrap()
                .matches("healthy outcome")
                .count(),
            1,
            "unchanged unknown runs must back off instead of repeating every scan"
        );
    }

    #[tokio::test]
    async fn a_stalled_map_host_does_not_delay_another_hosts_poll() {
        for slow_host in ["a-slow-host", "z-slow-host"] {
            let dir = tempfile::tempdir().unwrap();
            let hub = hub(dir.path());
            let p = {
                let mut s = hub.store.lock().unwrap();
                let p = s.create_project("P").unwrap();
                s.configure_project(
                    &p.id,
                    Some("local".into()),
                    [("local".into(), dir.path().to_str().unwrap().into())].into(),
                )
                .unwrap();
                p.id
            };
            for name in ["slow", "healthy"] {
                std::fs::create_dir_all(dir.path().join(name).join("issues")).unwrap();
                std::fs::write(dir.path().join(name).join("map.md"), "# Original\n").unwrap();
            }
            let first = hub
                .register_map(None, &p, "local", "slow/map.md", None)
                .await
                .unwrap();
            let second = hub
                .register_map(None, &p, "local", "healthy/map.md", None)
                .await
                .unwrap();
            // Different source hosts; the first observation is deliberately stalled.
            hub.store.lock().unwrap().data.planning.maps[0].source.host = slow_host.into();
            let gate = hub.observation_lock(&first.id);
            let held = gate.lock().await;
            let task = tokio::spawn(
                hub.clone()
                    .run_source_sweep(SourceSweep::RefreshMaps, Duration::from_millis(40)),
            );
            for title in ["Updated", "Updated again"] {
                std::fs::write(dir.path().join("healthy/map.md"), format!("# {title}\n")).unwrap();
                let updated = tokio::time::timeout(Duration::from_secs(1), async {
                    loop {
                        if hub
                            .store
                            .lock()
                            .unwrap()
                            .data
                            .planning
                            .maps
                            .iter()
                            .find(|m| m.id == second.id)
                            .unwrap()
                            .snapshot
                            .as_ref()
                            .unwrap()
                            .title
                            == title
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await;
                assert!(
                    updated.is_ok(),
                    "a stalled host delayed healthy map refresh {title:?}"
                );
            }
            task.abort();
            assert!(matches!(task.await, Err(error) if error.is_cancelled()));
            drop(held);
        }
    }

    #[tokio::test]
    async fn dismissal_requires_verified_absence_and_is_audited_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        let panes = dir.path().join("panes");
        std::fs::write(&bin, format!("#!/bin/sh\ncat '{}'\n", panes.display())).unwrap();
        std::fs::write(
            &panes,
            r#"{"panes":[{"pane_id":"w2:p2","terminal_id":"recorded"}]}"#,
        )
        .unwrap();
        let mut hub = hub(dir.path());
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
        let question = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Archive").unwrap();
            let workstream = store.create_workstream(&project.id, "Runs").unwrap();
            let run = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.pane_id = Some("w1:p1".into());
                    r.terminal_id = Some("recorded".into());
                    r.agent_session = Some("original-conversation".into());
                    r.exited_ms = Some(1);
                })
                .unwrap();
            let q = store
                .ask_question(&run.id, "Keep this question?", &[])
                .unwrap();
            store.answer_question(&q.id, "Keep this answer").unwrap()
        };
        let request = || {
            serde_json::from_value(serde_json::json!({
                "op": "dismiss_question", "question_id": question.id
            }))
            .expect("owner dismissal request must be supported")
        };
        assert!(matches!(hub.handle(request()).await, Response::Err { .. }));
        std::fs::write(
            &panes,
            r#"{"panes":[{"pane_id":"w1:p1","terminal_id":"recorded"}]}"#,
        )
        .unwrap();
        assert!(matches!(hub.handle(request()).await, Response::Err { .. }));
        std::fs::write(&panes, r#"{"panes":[]}"#).unwrap();
        let fault = dir.path().join("state.json.tmp");
        std::fs::create_dir(&fault).unwrap();
        assert!(matches!(hub.handle(request()).await, Response::Err { .. }));
        assert_eq!(
            hub.store.lock().unwrap().question(&question.id),
            Some(&question)
        );
        std::fs::remove_dir(&fault).unwrap();
        assert!(matches!(
            hub.handle(request()).await,
            Response::Question { ok: true, .. }
        ));
        drop(hub);
        let store = Store::open(dir.path().join("state.json")).unwrap();
        let saved = serde_json::to_value(store.question(&question.id).unwrap()).unwrap();
        assert_eq!(saved["status"], "dismissed");
        assert_eq!(saved["text"], question.text);
        assert_eq!(saved["answer"], "Keep this answer");
        let events = store.ledger_events().unwrap();
        let matching: Vec<_> = events
            .iter()
            .filter(|e| e.kind == "question_dismissed")
            .collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].actor, "owner");
        assert_eq!(matching[0].outcome.as_deref(), Some(question.id.as_str()));
        assert!(matching[0].at_ms >= question.answered_ms.unwrap());
    }

    #[tokio::test]
    async fn batch_dismissal_requires_verified_absence_rolls_back_and_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        let panes = dir.path().join("panes");
        std::fs::write(&bin, format!("#!/bin/sh\ncat '{}'\n", panes.display())).unwrap();
        std::fs::write(
            &panes,
            r#"{"panes":[{"pane_id":"w2:p2","terminal_id":"recorded"}]}"#,
        )
        .unwrap();
        let mut hub = hub(dir.path());
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
        let (run_id, batch) = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Archive").unwrap();
            let workstream = store.create_workstream(&project.id, "Runs").unwrap();
            let run = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.pane_id = Some("w1:p1".into());
                    r.terminal_id = Some("recorded".into());
                    r.agent_session = Some("original-conversation".into());
                    r.exited_ms = Some(1);
                })
                .unwrap();
            let input = |text: &str| crate::state::BatchQuestionInput {
                text: text.into(),
                choices: vec![],
                recommendation: None,
            };
            let view = store
                .ask_question_batch(&run.id, "batch-request", vec![input("One?"), input("Two?")])
                .unwrap();
            // One question is answered and saved; its answer must be retained.
            let view = store
                .answer_question_batch(
                    &view.batch.id,
                    crate::state::BatchSubmission {
                        request_id: "answer-one".into(),
                        version: view.batch.version,
                        answers: vec![crate::state::BatchAnswer {
                            question_id: view.questions[0].id.clone(),
                            answer: "Keep this answer".into(),
                            note: None,
                        }],
                        shared_note: None,
                    },
                )
                .unwrap();
            (run.id, view.batch.id)
        };
        let request = || Request::DismissQuestionBatch {
            batch_id: batch.clone(),
        };
        let open = |hub: &Hub| {
            hub.store
                .lock()
                .unwrap()
                .data
                .questions
                .iter()
                .filter(|q| q.run_id == run_id && q.status.is_open())
                .count()
        };
        // Live terminal, then same terminal id: absence is not verified.
        assert!(matches!(hub.handle(request()).await, Response::Err { .. }));
        assert_eq!(open(&hub), 2);
        std::fs::write(&panes, r#"{"panes":[]}"#).unwrap();
        // A failed save rolls back every question and the batch version.
        let before = hub.store.lock().unwrap().data.clone();
        let fault = dir.path().join("state.json.tmp");
        std::fs::create_dir(&fault).unwrap();
        assert!(matches!(hub.handle(request()).await, Response::Err { .. }));
        assert_eq!(hub.store.lock().unwrap().data.questions, before.questions);
        assert_eq!(
            hub.store.lock().unwrap().data.question_batches,
            before.question_batches
        );
        std::fs::remove_dir(&fault).unwrap();
        assert!(matches!(
            hub.handle(request()).await,
            Response::QuestionBatch { ok: true, .. }
        ));
        assert_eq!(open(&hub), 0);
        // Repeating is idempotent and records no second event.
        assert!(matches!(
            hub.handle(request()).await,
            Response::QuestionBatch { ok: true, .. }
        ));
        drop(hub);
        let store = Store::open(dir.path().join("state.json")).unwrap();
        let view = store.question_batch(&run_id, &batch).unwrap();
        assert!(view
            .questions
            .iter()
            .all(|q| q.status == crate::state::QuestionStatus::Dismissed));
        assert_eq!(
            view.questions[0].answer.as_deref(),
            Some("Keep this answer")
        );
        assert_eq!(view.questions[0].text, "One?");
        let events = store.ledger_events().unwrap();
        let matching: Vec<_> = events
            .iter()
            .filter(|e| e.kind == "question_dismissed")
            .collect();
        assert_eq!(matching.len(), 2);
        assert!(matching.iter().all(|e| e.actor == "owner" && e.at_ms > 0));
    }

    /// A hub whose recorded terminal is verifiably absent, with one batch of
    /// `count` questions, the first `deliver` of them answered and delivered.
    fn absent_terminal_batch(dir: &Path, count: usize, deliver: usize) -> (Arc<Hub>, String) {
        let bin = dir.join("herdr");
        std::fs::write(&bin, "#!/bin/sh\necho '{\"panes\":[]}'\n").unwrap();
        let mut hub = hub(dir);
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
        let batch = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Dismiss").unwrap();
            let workstream = store.create_workstream(&project.id, "Runs").unwrap();
            let run = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.pane_id = Some("w1:p1".into());
                    r.terminal_id = Some("recorded".into());
                    r.exited_ms = Some(1);
                })
                .unwrap();
            let inputs = (0..count)
                .map(|n| crate::state::BatchQuestionInput {
                    text: format!("Q{n}?"),
                    choices: vec![],
                    recommendation: None,
                })
                .collect();
            let view = store
                .ask_question_batch(&run.id, "batch-request", inputs)
                .unwrap();
            let ids: Vec<String> = view.questions.iter().map(|q| q.id.clone()).collect();
            let view = store
                .answer_question_batch(
                    &view.batch.id,
                    crate::state::BatchSubmission {
                        request_id: "answer".into(),
                        version: view.batch.version,
                        answers: ids
                            .iter()
                            .map(|id| crate::state::BatchAnswer {
                                question_id: id.clone(),
                                answer: "Yes".into(),
                                note: None,
                            })
                            .collect(),
                        shared_note: None,
                    },
                )
                .unwrap();
            for id in ids.iter().take(deliver) {
                store.confirm_delivery(id).unwrap();
            }
            view.batch.id
        };
        (hub, batch)
    }

    fn dismissed_events(hub: &Hub) -> usize {
        hub.store
            .lock()
            .unwrap()
            .ledger_events()
            .unwrap()
            .iter()
            .filter(|e| e.kind == "question_dismissed")
            .count()
    }

    #[tokio::test]
    async fn repeating_a_batch_dismissal_returns_the_recorded_state_without_a_new_event() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, batch) = absent_terminal_batch(dir.path(), 2, 0);
        let request = || Request::DismissQuestionBatch {
            batch_id: batch.clone(),
        };
        let Response::QuestionBatch { view: first, .. } = hub.handle(request()).await else {
            panic!("first dismissal must succeed");
        };
        assert_eq!(dismissed_events(&hub), 2);
        let Response::QuestionBatch {
            ok, view: second, ..
        } = hub.handle(request()).await
        else {
            panic!("a repeat must return the recorded batch, not an error");
        };
        assert!(ok);
        assert_eq!(second.batch.version, first.batch.version);
        assert!(second
            .questions
            .iter()
            .all(|q| q.status == crate::state::QuestionStatus::Dismissed));
        assert_eq!(dismissed_events(&hub), 2, "no event for the repeat");
    }

    #[tokio::test]
    async fn dismissing_a_mixed_batch_dismisses_only_the_open_questions() {
        use crate::state::QuestionStatus::{Delivered, Dismissed};
        let dir = tempfile::tempdir().unwrap();
        let (hub, batch) = absent_terminal_batch(dir.path(), 2, 1);
        let request = || Request::DismissQuestionBatch {
            batch_id: batch.clone(),
        };
        let Response::QuestionBatch { view, .. } = hub.handle(request()).await else {
            panic!("a batch with an open question must be dismissible");
        };
        let statuses: Vec<_> = view.questions.iter().map(|q| q.status).collect();
        assert_eq!(statuses, vec![Delivered, Dismissed]);
        assert_eq!(dismissed_events(&hub), 1, "only the open question");
        // Now some Dismissed and some Delivered, none open: a repeat is Ok.
        let Response::QuestionBatch { view: again, .. } = hub.handle(request()).await else {
            panic!("a repeat on a mixed settled batch must succeed");
        };
        let statuses: Vec<_> = again.questions.iter().map(|q| q.status).collect();
        assert_eq!(statuses, vec![Delivered, Dismissed]);
        assert_eq!(again.batch.version, view.batch.version);
        assert_eq!(dismissed_events(&hub), 1);
    }

    #[tokio::test]
    async fn batch_dismissal_refuses_a_batch_with_nothing_dismissed() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (batch, question_ids) = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Dismiss").unwrap();
            let workstream = store.create_workstream(&project.id, "Runs").unwrap();
            let run = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            let view = store
                .ask_question_batch(
                    &run.id,
                    "batch-request",
                    vec![crate::state::BatchQuestionInput {
                        text: "One?".into(),
                        choices: vec![],
                        recommendation: None,
                    }],
                )
                .unwrap();
            let ids: Vec<String> = view.questions.iter().map(|q| q.id.clone()).collect();
            let view = store
                .answer_question_batch(
                    &view.batch.id,
                    crate::state::BatchSubmission {
                        request_id: "answer-one".into(),
                        version: view.batch.version,
                        answers: vec![crate::state::BatchAnswer {
                            question_id: ids[0].clone(),
                            answer: "Yes".into(),
                            note: None,
                        }],
                        shared_note: None,
                    },
                )
                .unwrap();
            for id in &ids {
                store.confirm_delivery(id).unwrap();
            }
            (view.batch.id, ids)
        };
        let events = |hub: &Hub| {
            hub.store
                .lock()
                .unwrap()
                .ledger_events()
                .unwrap()
                .iter()
                .filter(|e| e.kind == "question_dismissed")
                .count()
        };
        assert!(hub
            .store
            .lock()
            .unwrap()
            .question(&question_ids[0])
            .is_some_and(|q| { q.status == crate::state::QuestionStatus::Delivered }));
        assert!(matches!(
            hub.handle(Request::DismissQuestionBatch {
                batch_id: batch.clone()
            })
            .await,
            Response::Err { .. }
        ));
        assert!(hub
            .store
            .lock()
            .unwrap()
            .dismiss_question_batch(&batch)
            .is_err());
        assert_eq!(events(&hub), 0);
    }

    #[tokio::test]
    async fn archive_accepts_failed_launches_only_with_recorded_non_launch_evidence() {
        use crate::planning::SourceStage;
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (failed, refused) = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Archive").unwrap();
            let workstream = store.create_workstream(&project.id, "Runs").unwrap();
            let mut create = |status, stage| {
                let run = store
                    .create_run(&workstream.id, "claude", "/tmp", "none")
                    .unwrap();
                store
                    .update_run(&run.id, |r| {
                        r.status = status;
                        r.source_stage = stage;
                    })
                    .unwrap()
                    .id
            };
            (
                create(RunStatus::Launching, Some(SourceStage::Claimed)),
                [
                    create(RunStatus::Unknown, Some(SourceStage::Starting)),
                    create(RunStatus::Launching, Some(SourceStage::Starting)),
                    create(RunStatus::Failed, Some(SourceStage::Starting)),
                    create(RunStatus::Failed, Some(SourceStage::Released)),
                    create(RunStatus::Failed, None),
                ],
            )
        };
        hub.fail_before_source_launch(&failed, anyhow::anyhow!("Starting save failed"))
            .await
            .unwrap();
        for id in refused {
            assert!(hub.archive_run(&id, true).await.is_err());
        }
        assert!(hub
            .archive_run(&failed, false)
            .await
            .unwrap()
            .archived_ms
            .is_some());
    }

    #[test]
    fn a_refused_resume_fails_without_the_never_started_proof() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        let project = store.create_project("P").unwrap();
        let workstream = store.create_workstream(&project.id, "W").unwrap();
        let mut run = store
            .create_run(&workstream.id, "claude", "/tmp", "none")
            .unwrap();
        record_line_limit_refusal(&mut run, true, "canonical mode");
        assert_eq!(run.status, RunStatus::Failed);
        assert!(run.detail.starts_with("Resume refused"));
        assert!(!run.start_refused_before_input && !run.proven_never_started());
        record_line_limit_refusal(&mut run, false, "canonical mode");
        assert!(run.start_refused_before_input && run.proven_never_started());
    }

    #[tokio::test]
    async fn a_failed_attention_save_is_still_reflected_in_the_view() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let run = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let w = store.create_workstream(&p.id, "W").unwrap();
            let r = store.create_run(&w.id, "claude", "/tmp", "none").unwrap();
            store
                .update_run(&r.id, |r| {
                    r.launch_prompt_outcome = Some(InputOutcome::DeliveryUnknown)
                })
                .unwrap()
        };
        // A directory where the temp file belongs fails the write for every
        // uid, root included (chmod is ignored by root).
        std::fs::create_dir(dir.path().join("state.json.tmp")).unwrap();
        let view = hub.view(run, &Ok(Vec::new())).await;
        assert!(
            view.run.attention_since_ms.is_some(),
            "attention state must not depend on a successful save"
        );
    }

    #[tokio::test]
    async fn background_attention_stays_in_the_queue_when_saving_fails() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("herdr");
        let frame = serde_json::json!({"panes": [{
            "pane_id": "w1:p1",
            "terminal_id": "recorded",
            "agent": "claude",
            "agent_session": "recorded-session",
            "agent_status": "blocked",
        }]});
        std::fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' '{frame}'\n")).unwrap();
        let mut hub = hub(dir.path());
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&script, "none");
        let (older, newer) = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Queue").unwrap();
            let workstream = store.create_workstream(&project.id, "Runs").unwrap();
            let older = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            store
                .update_run(&older.id, |run| {
                    run.status = RunStatus::Running;
                    run.pane_id = Some("w1:p1".into());
                    run.terminal_id = Some("recorded".into());
                    run.agent_session = Some("recorded-session".into());
                    run.created_ms = 1;
                })
                .unwrap();
            let newer = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            (older.id, newer.id)
        };
        let fetch = |attention| {
            hub.handle(Request::RunSummariesV1 {
                cursor: None,
                limit: Some(1),
                filter: crate::run_list::RunFilter {
                    attention,
                    ..Default::default()
                },
            })
        };
        let Response::RunSummariesV1 { runs, .. } = Box::pin(fetch(false)).await else {
            panic!("missing recent page");
        };
        assert_eq!(runs[0].id, newer);
        let previous = std::fs::read(dir.path().join("state.json")).unwrap();
        std::fs::create_dir(dir.path().join("state.json.tmp")).unwrap();
        let snapshot = hub.host_panes(LOCAL_HOST).await;
        assert!(snapshot.is_ok());
        hub.record_attention_observation(LOCAL_HOST, &snapshot);
        let since = hub
            .recorded_run(&older)
            .unwrap()
            .attention_since_ms
            .expect("background observation retains queue age before a detail read");
        tokio::time::sleep(Duration::from_millis(5)).await;
        hub.record_attention_observation(LOCAL_HOST, &snapshot);
        let Response::RunSummariesV1 { runs, .. } = Box::pin(fetch(true)).await else {
            panic!("missing attention page");
        };
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, older);
        assert_eq!(runs[0].attention_since_ms, Some(since));
        assert_eq!(
            std::fs::read(dir.path().join("state.json")).unwrap(),
            previous
        );
    }

    /// A failed, never-started Map run whose ticket claim sits on `host`.
    fn failed_map_run(hub: &Hub, host: &str) -> String {
        use crate::planning::{MapSource, RunSource, SourceStage};
        {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Archive").unwrap();
            let workstream = store.create_workstream(&project.id, "Runs").unwrap();
            let settings = crate::workflow::EffectiveLaunch {
                agent_kind: crate::state::AgentKind::None,
                workstream_id: workstream.id.clone(),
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
            };
            let source = MapSource {
                host: host.into(),
                checkout: "/c".into(),
                path: ".scratch/m".into(),
                spoke_id: None,
                herdr_session: "none".into(),
            };
            let run = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Failed;
                    r.source_stage = Some(SourceStage::Claimed);
                    r.source_request_id = Some("token".into());
                    r.source_preview = Some(crate::planning::SourcePreview {
                        request: crate::planning::SourceRequest::Document {
                            attachment_id: "a".into(),
                        },
                        options: Default::default(),
                        source: RunSource::Map {
                            map_id: "m".into(),
                            ticket: 1,
                            ticket_path: "1.md".into(),
                            revision: "r".into(),
                            source: source.clone(),
                            registration: Box::new(source),
                        },
                        settings,
                        execution_spoke_id: None,
                        execution_session: None,
                    });
                })
                .unwrap()
                .id
        }
    }

    #[tokio::test]
    async fn never_started_archive_waits_for_the_ticket_claim_release() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let id = failed_map_run(&hub, "offline-host");
        let error = hub.archive_run(&id, false).await.unwrap_err().to_string();
        assert!(error.contains("claim"), "{error}");
        assert!(hub.recorded_run(&id).unwrap().archived_ms.is_none());
    }

    #[tokio::test]
    async fn an_accepted_source_launch_is_replayed_even_when_the_host_target_is_unverified() {
        // F2b #16: replay precedes the strict Herdr target check.
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let preview = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Replay").unwrap();
            let workstream = store.create_workstream(&project.id, "Runs").unwrap();
            let settings = crate::workflow::EffectiveLaunch {
                agent_kind: crate::state::AgentKind::None,
                workstream_id: workstream.id.clone(),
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
            };
            let source = crate::planning::MapSource {
                host: "local".into(),
                checkout: "/c".into(),
                path: ".scratch/m".into(),
                spoke_id: None,
                herdr_session: "none".into(),
            };
            let preview = crate::planning::SourcePreview {
                request: crate::planning::SourceRequest::Document {
                    attachment_id: "a".into(),
                },
                options: Default::default(),
                source: crate::planning::RunSource::Map {
                    map_id: "m".into(),
                    ticket: 1,
                    ticket_path: "1.md".into(),
                    revision: "r".into(),
                    source: source.clone(),
                    registration: Box::new(source),
                },
                settings,
                execution_spoke_id: None,
                execution_session: Some("none".into()),
            };
            let run = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            let preview_for_run = preview.clone();
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Unknown;
                    r.source_request_id = Some("replay-1".into());
                    r.source_preview = Some(preview_for_run);
                })
                .unwrap();
            store.data.local_herdr_target = None;
            preview
        };
        let run = hub.launch_source("replay-1", &preview).await.unwrap();
        assert_eq!(run.source_request_id.as_deref(), Some("replay-1"));
        // A genuinely new request still needs a verified target.
        let error = hub.launch_source("replay-2", &preview).await.unwrap_err();
        assert!(error.to_string().contains("Herdr target"), "{error:#}");
    }

    #[tokio::test]
    async fn a_permanently_unreleasable_claim_is_abandoned_only_by_an_explicit_owner_archive() {
        // F2b #2: a dropped host (or replaced spoke, or deleted checkout) can
        // never confirm the release; the owner must still be able to archive.
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let id = failed_map_run(&hub, "offline-host");
        let error = hub.archive_run(&id, false).await.unwrap_err().to_string();
        assert!(error.contains("cannot be released"), "{error}");
        assert!(error.contains("Archive anyway"), "{error}");
        assert!(hub.recorded_run(&id).unwrap().archived_ms.is_none());
        let run = hub.archive_run(&id, true).await.unwrap();
        assert!(run.archived_ms.is_some());
        assert!(run.claim_abandoned);
        assert!(!run.source_release_pending());
        assert!(
            run.detail.contains("Claim abandoned by owner"),
            "{}",
            run.detail
        );
        assert!(run.detail.contains("unknown host"), "{}", run.detail);
    }

    #[test]
    fn only_permanent_release_errors_may_be_abandoned() {
        let error = |kind: &str, message: &str| HerdrError {
            kind: kind.into(),
            message: message.into(),
        };
        for permanent in [
            error(
                "identity_mismatch",
                "the run no longer belongs to this spoke",
            ),
            error("remote_mcp", "unknown host linux"),
            error("remote_mcp", "project checkout is unavailable"),
            error("remote_mcp", "map source is unavailable"),
        ] {
            assert!(release_error_is_permanent(&permanent), "{permanent:?}");
        }
        for transient in [
            error("link_lost", "link lost"),
            error("timeout", "no reply"),
            error("host_unreachable", "ssh: connection refused"),
            error("ambiguous", "unclear"),
            error("remote_mcp", "previous map read is still in progress"),
        ] {
            assert!(!release_error_is_permanent(&transient), "{transient:?}");
        }
    }

    #[test]
    fn a_successful_release_clears_the_stale_retained_claim_diagnostic() {
        // F2b #15.
        let failed =
            format!("Ticket claim refused; nothing launched: x{RELEASE_DIAGNOSTIC}link lost");
        assert_eq!(
            without_release_diagnostic(&failed),
            "Ticket claim refused; nothing launched: x"
        );
        assert_eq!(
            without_release_diagnostic(
                "Ticket claim outcome unknown; nothing launched; reconciling own claim: y"
            ),
            "Ticket claim outcome unknown; nothing launched: y"
        );
    }

    #[tokio::test]
    async fn the_release_sweep_selects_only_runs_with_a_claim_to_release() {
        // F2b #13: a failed Document run can never be released; stop re-listing it.
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let map_run = failed_map_run(&hub, "local");
        let document_run = {
            let mut store = hub.store.lock().unwrap();
            let ws = store.data.workstreams[0].id.clone();
            let run = store.create_run(&ws, "claude", "/tmp", "none").unwrap();
            let preview = store
                .data
                .runs
                .iter()
                .find(|r| r.id == map_run)
                .unwrap()
                .source_preview
                .clone()
                .map(|mut p| {
                    p.source = crate::planning::RunSource::Document {
                        artifact_id: "a".into(),
                        attachment_id: "b".into(),
                        attachment_revision: 1,
                        reference: crate::planning::DocumentReference::Url {
                            url: "https://example.com/d".into(),
                        },
                    };
                    p
                });
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Failed;
                    r.source_stage = Some(crate::planning::SourceStage::Claimed);
                    r.source_request_id = Some("doc-token".into());
                    r.source_preview = preview;
                })
                .unwrap()
                .id
        };
        let work = hub.source_sweep_work(SourceSweep::ReleaseClaims);
        let selected: Vec<&String> = work.values().flatten().collect();
        assert!(selected.contains(&&map_run), "{work:?}");
        assert!(!selected.contains(&&document_run), "{work:?}");
    }

    #[tokio::test]
    async fn a_panicking_host_task_does_not_end_the_sweeper_or_stall_its_host() {
        // F2b #9.
        let mut tasks = tokio::task::JoinSet::new();
        let mut hosts = HashMap::new();
        let mut active: HashSet<String> = ["bad".to_string(), "good".to_string()].into();
        let bad = tasks.spawn(async { panic!("injected host failure") });
        hosts.insert(bad.id(), "bad".to_string());
        let good = tasks.spawn(async { "good".to_string() });
        hosts.insert(good.id(), "good".to_string());
        while let Some(result) = tasks.join_next_with_id().await {
            settle_sweep_task(result, &mut hosts, &mut active);
        }
        assert!(active.is_empty(), "{active:?}");
        assert!(hosts.is_empty());
    }

    fn retired_map(hub: &Hub, checkout: &Path) -> (String, u64) {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Maps").unwrap();
        let source = crate::planning::MapSource {
            host: "local".into(),
            checkout: checkout.to_str().unwrap().into(),
            path: "map.md".into(),
            spoke_id: None,
            herdr_session: "none".into(),
        };
        store
            .data
            .projects
            .iter_mut()
            .find(|p| p.id == project.id)
            .unwrap()
            .checkouts
            .insert("local".into(), source.checkout.clone());
        let mut retired = std::collections::BTreeSet::new();
        retired.insert(3);
        store.data.planning.maps.push(crate::planning::TrackedMap {
            id: "m".into(),
            project_id: project.id,
            source,
            default_workstream_id: None,
            snapshot: None,
            unavailable: None,
            last_checked_ms: 0,
            attention_since_ms: None,
            source_problem_since_ms: None,
            retired_numbers: retired,
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
            archive: None,
        });
        ("m".into(), 1)
    }

    async fn registered_map(hub: &Hub, dir: &Path) -> crate::planning::TrackedMap {
        std::fs::create_dir_all(dir.join("issues")).unwrap();
        std::fs::write(dir.join("map.md"), "# Lifecycle map\n").unwrap();
        std::fs::write(
            dir.join("issues/01-first.md"),
            "# First\nType: task\nStatus: open\n\n## Demo\nFixture only.\n",
        )
        .unwrap();
        let project = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Lifecycle").unwrap();
            store
                .data
                .projects
                .iter_mut()
                .find(|p| p.id == project.id)
                .unwrap()
                .checkouts
                .insert(LOCAL_HOST.into(), dir.to_string_lossy().into());
            store.save().unwrap();
            project.id
        };
        hub.register_map(None, &project, LOCAL_HOST, "map.md", None)
            .await
            .unwrap()
    }
    async fn lifecycle(hub: &Arc<Hub>, map: &str, action: crate::planning::MapAction) -> Response {
        let revision = hub
            .store
            .lock()
            .unwrap()
            .data
            .map_lifecycle_preview(map, action)
            .unwrap()
            .registration_revision;
        hub.handle(Request::ApplyMapLifecycle {
            map_id: map.into(),
            action,
            registration_revision: revision,
        })
        .await
    }

    /// A failed run on `map` whose ticket claim has not been released.
    fn failed_run_on(hub: &Hub, map: &crate::planning::TrackedMap) -> String {
        let id = failed_map_run(hub, "local");
        let mut store = hub.store.lock().unwrap();
        store
            .update_run(&id, |r| {
                r.exited_ms = Some(1);
                if let Some(crate::planning::RunSource::Map {
                    map_id,
                    source,
                    registration,
                    ..
                }) = r.source_preview.as_mut().map(|p| &mut p.source)
                {
                    *map_id = map.id.clone();
                    *source = map.source.clone();
                    **registration = map.source.clone();
                }
            })
            .unwrap();
        id
    }

    #[tokio::test]
    async fn archive_never_lets_a_pending_claim_release_write_the_source() {
        use crate::planning::MapAction;
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let map = registered_map(&hub, dir.path()).await;
        let ticket = dir.path().join("issues/01-first.md");
        std::fs::write(
            &ticket,
            "# First\nType: task\nStatus: claimed\nDrover claim: token\n\n## Demo\nFixture only.\n",
        )
        .unwrap();
        let run = failed_run_on(&hub, &map);
        assert!(matches!(
            lifecycle(&hub, &map.id, MapAction::Archive).await,
            Response::Map { ok: true, .. }
        ));
        let before = std::fs::read(&ticket).unwrap();
        let work = hub.source_sweep_work(SourceSweep::ReleaseClaims);
        assert!(!work.values().flatten().any(|id| *id == run), "{work:?}");
        assert!(matches!(
            hub.release_failed_source(&run).await,
            ReleaseOutcome::Retained { .. }
        ));
        assert_eq!(std::fs::read(&ticket).unwrap(), before, "source untouched");
        assert!(hub.recorded_run(&run).unwrap().source_release_pending());
        // After Restore the release resumes.
        lifecycle(&hub, &map.id, MapAction::Restore).await;
        let work = hub.source_sweep_work(SourceSweep::ReleaseClaims);
        assert!(work.values().flatten().any(|id| *id == run), "{work:?}");
    }

    #[tokio::test]
    async fn claim_attention_is_quiet_for_archived_and_detached_maps_and_returns_on_restore() {
        use crate::planning::MapAction;
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let map = registered_map(&hub, dir.path()).await;
        let id = failed_run_on(&hub, &map);
        let attention = |hub: &Hub| {
            let store = hub.store.lock().unwrap();
            let run = store.data.runs.iter().find(|r| r.id == id).unwrap();
            (
                claim_attention(&store.data, run),
                crate::run_controls::claim_needs_attention(&store.data, run),
            )
        };
        assert_eq!(attention(&hub), (true, true));
        lifecycle(&hub, &map.id, MapAction::Archive).await;
        assert_eq!(attention(&hub), (false, true));
        lifecycle(&hub, &map.id, MapAction::Restore).await;
        assert_eq!(attention(&hub), (true, true));
        // Detach releases the claim, so the reminder stays gone.
        hub.store
            .lock()
            .unwrap()
            .update_run(&id, |r| r.status = RunStatus::Failed)
            .unwrap();
        lifecycle(&hub, &map.id, MapAction::Detach).await;
        assert!(!attention(&hub).0);
    }

    #[tokio::test]
    async fn archived_map_refuses_a_duplicate_registration_and_offers_restore() {
        use crate::planning::MapAction;
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let map = registered_map(&hub, dir.path()).await;
        assert!(matches!(
            lifecycle(&hub, &map.id, MapAction::Archive).await,
            Response::Map { ok: true, .. }
        ));
        let error = hub
            .register_map(None, &map.project_id, LOCAL_HOST, "map.md", None)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("archived") && error.contains("Restore"),
            "{error}"
        );
        assert_eq!(hub.store.lock().unwrap().data.planning.maps.len(), 1);
        // The archived registration cannot be edited or refreshed either.
        assert!(hub.refresh_map(&map.id).await.is_err());
        assert!(hub
            .register_map(
                Some(map.id.clone()),
                &map.project_id,
                LOCAL_HOST,
                "map.md",
                None
            )
            .await
            .is_err());
        match lifecycle(&hub, &map.id, MapAction::Restore).await {
            Response::Map { map: restored, .. } => {
                assert!(restored.archive.is_none());
                assert_eq!(restored.unavailable, None, "restore re-read the source");
                assert_eq!(restored.snapshot.unwrap().tickets.len(), 1);
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn restore_of_a_missing_source_still_restores_and_marks_it_unavailable() {
        use crate::planning::MapAction;
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let map = registered_map(&hub, dir.path()).await;
        lifecycle(&hub, &map.id, MapAction::Archive).await;
        std::fs::remove_file(dir.path().join("map.md")).unwrap();
        match lifecycle(&hub, &map.id, MapAction::Restore).await {
            Response::Map { map: restored, .. } => {
                assert!(restored.archive.is_none());
                assert!(restored.unavailable.is_some());
                assert!(restored.snapshot.is_some(), "last valid snapshot kept");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn detach_with_a_missing_source_then_re_register_starts_fresh() {
        use crate::planning::MapAction;
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let map = registered_map(&hub, dir.path()).await;
        {
            let mut store = hub.store.lock().unwrap();
            store.data.planning.maps[0].retired_numbers.insert(7);
            store.data.planning.maps[0]
                .retired_tickets
                .insert(7, ("issues/07.md".into(), "Old".into()));
            store.save().unwrap();
        }
        std::fs::remove_file(dir.path().join("map.md")).unwrap();
        assert!(matches!(
            lifecycle(&hub, &map.id, MapAction::Detach).await,
            Response::Done { ok: true }
        ));
        assert!(hub.store.lock().unwrap().data.planning.maps.is_empty());
        std::fs::write(dir.path().join("map.md"), "# Lifecycle map\n").unwrap();
        // The retired ID can never rebind to a later registration.
        let error = hub
            .register_map(
                Some(map.id.clone()),
                &map.project_id,
                LOCAL_HOST,
                "map.md",
                None,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("detached"), "{error}");
        let fresh = hub
            .register_map(None, &map.project_id, LOCAL_HOST, "map.md", None)
            .await
            .unwrap();
        assert_ne!(fresh.id, map.id);
        assert!(fresh.retired_numbers.is_empty() && fresh.retired_tickets.is_empty());
        assert_eq!(fresh.registration_revision, 1);
        let store = hub.store.lock().unwrap();
        assert_eq!(store.data.planning.detached[&map.id].title, "Lifecycle map");
    }

    #[test]
    fn the_ledger_records_archive_restore_detach_and_released_claims() {
        use crate::planning::{DetachedMap, MapArchive};
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (id, _) = retired_map(&hub, dir.path());
        let old = hub.store.lock().unwrap().data.clone();
        let mut archived = old.clone();
        archived.planning.maps[0].archive = Some(MapArchive { at_ms: 1 });
        let kinds = |from: &crate::state::StateData, to: &crate::state::StateData| {
            crate::ledger::changes(from, to)
                .into_iter()
                .map(|e| (e.kind, e.outcome))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds(&old, &archived),
            [("map_archived".to_string(), Some(id.clone()))]
        );
        assert_eq!(
            kinds(&archived, &old),
            [("map_restored".to_string(), Some(id.clone()))]
        );
        let mut detached = old.clone();
        let project_id = detached.planning.maps.remove(0).project_id;
        detached.planning.detached.insert(
            id.clone(),
            DetachedMap {
                project_id,
                title: "Title".into(),
                at_ms: 1,
            },
        );
        assert_eq!(
            kinds(&old, &detached),
            [("map_detached".to_string(), Some(id))]
        );
    }

    #[tokio::test]
    async fn a_release_that_committed_is_not_reported_as_refused_when_the_refresh_is_busy() {
        // F2b #18: the number is free; a retry would say "not retired".
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (map, revision) = retired_map(&hub, dir.path());
        hub.local_map_reads.lock().unwrap().insert(map.clone());
        let response = hub
            .handle(Request::ReleaseRetiredTicket {
                map_id: map.clone(),
                ticket: 3,
                registration_revision: revision,
            })
            .await;
        assert!(
            matches!(response, Response::Map { ok: true, .. }),
            "{response:?}"
        );
        assert!(hub.store.lock().unwrap().data.planning.maps[0]
            .retired_numbers
            .is_empty());
    }

    #[tokio::test]
    async fn exhausted_local_map_read_capacity_marks_the_map_unavailable() {
        // F2b #18 (second half): an unreadable map must not keep a stale snapshot.
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (map, _) = retired_map(&hub, dir.path());
        for n in 0..16 {
            hub.local_map_reads
                .lock()
                .unwrap()
                .insert(format!("other{n}"));
        }
        let tracked = hub.refresh_map(&map).await.unwrap();
        assert!(
            tracked
                .unavailable
                .as_deref()
                .is_some_and(|u| u.contains("capacity")),
            "{tracked:?}"
        );
    }

    #[tokio::test]
    async fn archive_requires_proof_that_the_recorded_terminal_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        std::fs::write(
            &bin,
            r#"#!/bin/sh
echo '{"panes":[{"pane_id":"w2:p2","terminal_id":"moved"}]}'
"#,
        )
        .unwrap();
        let mut hub = hub(dir.path());
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
        let (moved, legacy, absent) = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Archive").unwrap();
            let workstream = store.create_workstream(&project.id, "Runs").unwrap();
            let mut create = |pane: Option<&str>, terminal: Option<&str>| {
                let run = store
                    .create_run(&workstream.id, "claude", "/tmp", "none")
                    .unwrap();
                store
                    .update_run(&run.id, |run| {
                        run.status = RunStatus::Running;
                        run.pane_id = pane.map(str::to_owned);
                        run.terminal_id = terminal.map(str::to_owned);
                    })
                    .unwrap()
                    .id
            };
            (
                create(Some("w1:p1"), Some("moved")),
                create(Some("w1:p1"), None),
                create(None, Some("absent")),
            )
        };
        for (id, reason) in [
            (moved, "different pane ID"),
            (legacy, "no terminal was recorded"),
        ] {
            let error = hub.archive_run(&id, true).await.unwrap_err();
            assert!(error.to_string().contains(reason), "{error:#}");
            assert!(hub.recorded_run(&id).unwrap().archived_ms.is_none());
        }
        assert!(hub
            .archive_run(&absent, true)
            .await
            .unwrap()
            .archived_ms
            .is_some());
    }

    #[tokio::test]
    async fn slow_archive_snapshot_does_not_block_pane_interactions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        let entered = dir.path().join("snapshot-started");
        std::fs::write(
            &bin,
            format!("#!/bin/sh\ntouch '{}'\nexec sleep 10\n", entered.display()),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut hub = hub(dir.path());
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
        let id = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("Archive").unwrap();
            let w = store.create_workstream(&p.id, "Runs").unwrap();
            let r = store.create_run(&w.id, "claude", "/tmp", "none").unwrap();
            store
                .update_run(&r.id, |r| {
                    r.status = RunStatus::Running;
                    r.terminal_id = Some("recorded".into());
                })
                .unwrap()
                .id
        };
        let archive = tokio::spawn({
            let hub = hub.clone();
            async move { hub.archive_run(&id, true).await }
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while !entered.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let other = tokio::time::timeout(
            Duration::from_millis(500),
            hub.decide_trust("unrelated-run", "request", true),
        )
        .await;
        archive.abort();
        assert!(matches!(archive.await, Err(error) if error.is_cancelled()));
        assert!(
            matches!(other, Ok(Err(error)) if error.to_string().contains("unknown run")),
            "archive snapshot blocked the unrelated trust request"
        );
    }

    #[tokio::test]
    async fn cancelled_pane_observer_leaves_waiters_a_fresh_snapshot() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        let started = dir.path().join("started");
        std::fs::write(&bin, format!(
            "#!/bin/sh\nif [ ! -f '{0}' ]; then touch '{0}'; exec sleep 10; fi\nprintf '%s\n' '{{\"panes\":[]}}'\n",
            started.display()
        )).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut hub = hub(dir.path());
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");

        let leader = tokio::spawn({
            let hub = hub.clone();
            async move { hub.handle(Request::Panes).await }
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let mut waiting = std::pin::pin!(hub.handle(Request::Panes));
        std::future::poll_fn(|cx| {
            assert!(std::future::Future::poll(waiting.as_mut(), cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        leader.abort();
        assert!(matches!(leader.await, Err(error) if error.is_cancelled()));
        let response = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap();
        assert!(matches!(
            response,
            Response::Panes {
                panes: Some(_),
                error: None,
                outage: None,
                ..
            }
        ));
    }

    #[test]
    fn a_state_directory_without_flock_support_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let _fault = crate::startup::FlockFault::inject(libc::ENOLCK);
        let error = lock_state_directory(dir.path(), "test.lock", "hub daemon").unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("the state directory needs a filesystem with flock support"),
            "{message}"
        );
        assert!(message.starts_with("locking hub daemon state directory "));
        assert!(message.contains("--spoke-socket"), "{message}");
    }

    #[test]
    fn writable_state_directory_error_explains_how_to_upgrade() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
        let error = lock_state_directory(dir.path(), "test.lock", "hub").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("0775") && message.contains("chmod go-w"));
    }

    #[tokio::test]
    async fn remote_outage_attention_excludes_completed_and_archived_runs() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let active = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Outage").unwrap();
            let ws = store.create_workstream(&project.id, "Runs").unwrap();
            store.upsert_host("remote", "example").unwrap();
            store.set_host_pin("remote", Some("spoke")).unwrap();
            store
                .set_host_status(
                    "remote",
                    &crate::host::LinkStatus {
                        herdr_target: None,
                        state: HostState::Unreachable,
                        detail: "offline".into(),
                        spoke_id: Some("spoke".into()),
                        herdr_session: Some("session".into()),
                        last_seen_ms: Some(1),
                        down_since_ms: Some(2),
                        outage: 1,
                        dismissed_outage: None,
                    },
                )
                .unwrap();
            let mut active = String::new();
            for (completed, archived) in [(None, None), (Some(1), None), (None, Some(1))] {
                let run = store
                    .create_run_on("remote", &ws.id, "claude", "/tmp", "session")
                    .unwrap();
                store
                    .update_run(&run.id, |run| {
                        run.spoke_id = Some("spoke".into());
                        run.status = RunStatus::Running;
                        run.completed_ms = completed;
                        run.archived_ms = archived;
                    })
                    .unwrap();
                if completed.is_none() && archived.is_none() {
                    active = run.id;
                }
            }
            active
        };
        let Response::RunSummariesV1 { runs, .. } = hub
            .handle(Request::RunSummariesV1 {
                cursor: None,
                limit: None,
                filter: crate::run_list::RunFilter {
                    attention: true,
                    ..Default::default()
                },
            })
            .await
        else {
            panic!("missing summary page");
        };
        assert_eq!(
            runs.iter().map(|run| run.id.as_str()).collect::<Vec<_>>(),
            [active]
        );
    }

    #[tokio::test]
    async fn attention_filter_includes_a_pending_native_request_like_the_needs_you_list() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let older = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("P").unwrap();
            let ws = store.create_workstream(&project.id, "W").unwrap();
            let older = store.create_run(&ws.id, "claude", "/tmp", "none").unwrap();
            store
                .update_run(&older.id, |r| {
                    r.status = RunStatus::Running;
                    // Stored request no longer live-blocked (so no attention age),
                    // still not dismissed: the UI lists it under Needs you.
                    r.native_approval_pending = true;
                })
                .unwrap();
            for _ in 0..3 {
                store.create_run(&ws.id, "claude", "/tmp", "none").unwrap();
            }
            older.id
        };
        let Response::RunSummariesV1 { runs, total, .. } = hub
            .handle(Request::RunSummariesV1 {
                cursor: None,
                limit: Some(1),
                filter: crate::run_list::RunFilter {
                    attention: true,
                    ..Default::default()
                },
            })
            .await
        else {
            panic!("missing summary page");
        };
        assert!(runs[0].native_request_pending);
        assert_eq!(
            runs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            [older.as_str()]
        );
        assert_eq!(total, 1);
    }

    #[tokio::test]
    async fn outage_summary_pages_reuse_the_monitored_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let mut hub = hub(dir.path());
        {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Outage").unwrap();
            let workstream = store.create_workstream(&project.id, "Runs").unwrap();
            for _ in 0..2 {
                store
                    .create_run(&workstream.id, "claude", "/tmp", "none")
                    .unwrap();
            }
        }
        let Response::Panes {
            error: Some(error), ..
        } = hub.handle(Request::Panes).await
        else {
            panic!("missing monitored outage");
        };
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::new("/usr/bin/false", "none");
        let mut cursor = None;
        for _ in 0..2 {
            let Response::RunSummariesV1 {
                runs, next_cursor, ..
            } = hub
                .handle(Request::RunSummariesV1 {
                    cursor,
                    limit: Some(1),
                    filter: Default::default(),
                })
                .await
            else {
                panic!("missing summary page");
            };
            assert!(
                runs[0].verification.reason.contains(&error.message),
                "{:?}",
                runs[0].verification
            );
            cursor = next_cursor;
        }
        assert!(cursor.is_none());
    }

    #[tokio::test]
    async fn concurrent_pane_requests_share_one_slow_snapshot() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        let log = dir.path().join("snapshots");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\necho snapshot >> '{}'\nsleep 0.2\necho '{{\"panes\":[]}}'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut hub = hub(dir.path());
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..6 {
            let hub = hub.clone();
            tasks.spawn(async move { hub.handle(Request::Panes).await });
        }
        // The single-snapshot assertion below pins sharing; the bound only
        // keeps a hung test from stalling the suite.
        tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(result) = tasks.join_next().await {
                assert!(matches!(
                    result.unwrap(),
                    Response::Panes {
                        panes: Some(_),
                        error: None,
                        ..
                    }
                ));
            }
        })
        .await
        .expect("pane polls queued a separate slow snapshot per request");
        assert_eq!(std::fs::read_to_string(log).unwrap().lines().count(), 1);
    }

    #[tokio::test]
    async fn disconnected_trust_decision_becomes_delivery_unknown_without_restart() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        let calls = dir.path().join("keys");
        let screen = "Directory: /tmp\nQuick safety check: Is this a project you created?\n\n ❯ No, exit\n   Yes, I trust this folder\n";
        std::fs::write(&bin, format!(r#"#!/bin/sh
case "$3 $4" in
'api snapshot') echo '{{"panes":[{{"pane_id":"p","terminal_id":"t","agent":"claude","agent_status":"blocked"}}]}}';;
'agent read') cat <<'SCREEN'
{screen}SCREEN
;;
'agent send-keys') echo keys >> '{}'; exec sleep 4;;
esac
"#, calls.display())).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut hub = hub(dir.path());
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
        let run = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let w = store.create_workstream(&p.id, "W").unwrap();
            let run = store.create_run(&w.id, "claude", "/tmp", "none").unwrap();
            store
                .update_run(&run.id, |r| {
                    r.pane_id = Some("p".into());
                    r.terminal_id = Some("t".into());
                    r.awaiting_owner = Some("trust_folder".into());
                })
                .unwrap()
        };
        let request_id = trust_id(&run, screen);
        let (mut client, server) = UnixStream::pair().unwrap();
        let conn = tokio::spawn(serve_conn(hub.clone(), server));
        let request = Request::DecideTrust {
            run_id: run.id.clone(),
            request_id: request_id.clone(),
            allow: true,
        };
        let mut bytes = serde_json::to_vec(&request).unwrap();
        bytes.push(b'\n');
        client.write_all(&bytes).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while std::fs::read_to_string(&calls).ok().as_deref() != Some("keys\n") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        drop(client);
        tokio::time::timeout(Duration::from_secs(1), conn)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            hub.recorded_run(&run.id)
                .unwrap()
                .trust_decision
                .unwrap()
                .outcome,
            InputOutcome::DeliveryUnknown
        );
        hub.decide_trust(&run.id, &request_id, true).await.unwrap();
        assert_eq!(std::fs::read_to_string(calls).unwrap().lines().count(), 1);
    }

    #[tokio::test]
    async fn a_client_that_half_closes_still_receives_its_answer_wait_reply() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (run_id, qid) = {
            let mut s = hub.store.lock().unwrap();
            let p = s.create_project("P").unwrap();
            let w = s.create_workstream(&p.id, "W").unwrap();
            let r = s.create_run(&w.id, "claude", "/tmp", "none").unwrap();
            let q = s.ask_question(&r.id, "Ready?", &[]).unwrap();
            (r.id, q.id)
        };
        let (mut client, server) = UnixStream::pair().unwrap();
        let conn = tokio::spawn(serve_conn(hub.clone(), server));
        let req = Request::WaitAnswer {
            run_id,
            question_id: qid,
            wait_ms: 300,
        };
        let mut line = serde_json::to_vec(&req).unwrap();
        line.push(b'\n');
        client.write_all(&line).await.unwrap();
        client.shutdown().await.unwrap();
        let mut reply = String::new();
        tokio::time::timeout(Duration::from_secs(5), client.read_to_string(&mut reply))
            .await
            .expect("hub never closed")
            .unwrap();
        assert!(
            reply.contains("\"ok\":true"),
            "no reply after half-close: {reply:?}"
        );
        conn.abort();
    }

    #[tokio::test]
    async fn a_client_that_hangs_up_does_not_leave_its_wait_running() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (run_id, qid) = {
            let mut s = hub.store.lock().unwrap();
            let p = s.create_project("P").unwrap();
            let w = s.create_workstream(&p.id, "W").unwrap();
            let r = s.create_run(&w.id, "claude", "/tmp", "none").unwrap();
            let q = s.ask_question(&r.id, "Ready?", &[]).unwrap();
            (r.id, q.id)
        };
        let (client, server) = UnixStream::pair().unwrap();
        let conn = tokio::spawn(serve_conn(hub.clone(), server));
        let (_, mut w) = client.into_split();
        let req = Request::WaitAnswer {
            run_id,
            question_id: qid,
            wait_ms: 3_600_000,
        };
        let mut line = serde_json::to_vec(&req).unwrap();
        line.push(b'\n');
        w.write_all(&line).await.unwrap();
        // Let the handler start waiting, then hang up.
        tokio::time::timeout(Duration::from_secs(1), async {
            while hub.active_waits.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("answer wait never registered");
        assert!(!conn.is_finished());
        drop(w);
        tokio::time::timeout(Duration::from_secs(2), conn)
            .await
            .expect("handler kept waiting after the client hung up")
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_millis(200), async {
            while !hub.active_waits.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("abandoned answer wait remained active");
    }
    #[tokio::test]
    async fn resume_tooltip_does_not_borrow_the_archive_refusal_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let run_id = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("P").unwrap();
            let ws = store.create_workstream(&project.id, "W").unwrap();
            let settings = crate::workflow::EffectiveLaunch {
                agent_kind: crate::state::AgentKind::Review,
                workstream_id: ws.id.clone(),
                workflow_id: "w".into(),
                workflow_revision: 1,
                workflow_name: "W".into(),
                host: "local".into(),
                cwd: "/tmp".into(),
                cli: "claude".into(),
                model: None,
                instructions: String::new(),
                prompt: "task".into(),
                final_prompt: "task".into(),
            };
            let run = store
                .create_run_with_launch(&ws.id, "claude", "/tmp", "none", Some(settings))
                .unwrap();
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.exited_ms = Some(10);
                    r.pane_id = Some("w1:p1".into());
                    r.terminal_id = Some("t".into());
                    r.agent_session = Some("01234567-89ab-cdef-0123-456789abcdef".into());
                })
                .unwrap();
            run.id
        };
        let Response::Continuations { continuation, .. } =
            hub.handle(Request::Continuations { run_id }).await
        else {
            panic!("missing continuation view");
        };
        // Resume additionally needs a process-verified macOS native session, so
        // it can be refused for an unrelated reason here; neither may borrow the
        // archive prefix, and Launch again exercises the absence reason itself.
        assert!(!continuation.resume.reason.contains("Archive refused"));
        assert!(!continuation.launch_again.enabled);
        assert!(
            continuation
                .launch_again
                .reason
                .starts_with("Launch again unavailable: "),
            "{}",
            continuation.launch_again.reason
        );
        assert!(!continuation.launch_again.reason.contains("Archive refused"));
    }

    #[tokio::test]
    async fn a_transient_missing_snapshot_never_marks_a_live_run_exited() {
        let dir = tempfile::tempdir().unwrap();
        let h = hub(dir.path());
        let run = {
            let mut store = h.store.lock().unwrap();
            let project = store.create_project("P").unwrap();
            let workstream = store.create_workstream(&project.id, "W").unwrap();
            let run = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.pane_id = Some("w1:p1".into());
                    r.terminal_id = Some("original".into());
                    r.agent_session = Some("native".into());
                })
                .unwrap();
            store.data.runs[0].clone()
        };
        let live: Pane = serde_json::from_value(serde_json::json!({"pane_id":"w1:p1","terminal_id":"original","agent":"claude","agent_session":"native","agent_status":"working","focused":false})).unwrap();
        let live = Ok(vec![live]);
        let gone: Result<Vec<Pane>, HerdrError> = Ok(Vec::new());
        let exited = |h: &Hub| h.recorded_run(&run.id).unwrap().exited_ms.is_some();
        let before = std::fs::read(dir.path().join("state.json")).ok();

        // Read-only GETs never write, however often the pane is missing.
        for _ in 0..3 {
            let _ = h.view(run.clone(), &gone).await;
        }
        assert!(!exited(&h));
        assert_eq!(std::fs::read(dir.path().join("state.json")).ok(), before);

        // A single missing snapshot is only pending. Even immediate repeats
        // (the same snapshot shared by overlapping requests) do not confirm.
        h.record_attention_observation(LOCAL_HOST, &gone);
        h.record_attention_observation(LOCAL_HOST, &gone);
        assert!(!exited(&h));

        // A recovered pane clears the pending absence, so the next miss is again a first.
        h.absences.with_gap_ms(0);
        h.record_attention_observation(LOCAL_HOST, &live);
        h.record_attention_observation(LOCAL_HOST, &gone);
        assert!(!exited(&h), "recovery must clear the pending absence");
        // An unreadable snapshot neither clears nor confirms.
        let unavailable = Err(HerdrError {
            kind: "unavailable".into(),
            message: "offline".into(),
        });
        h.record_attention_observation(LOCAL_HOST, &unavailable);
        assert!(!exited(&h));

        // Two consecutive absences, far enough apart, still record the exit.
        h.record_attention_observation(LOCAL_HOST, &gone);
        assert!(exited(&h));
    }
    #[tokio::test]
    async fn shared_native_observation_records_natural_exit_without_controls_and_refuses_unknowns()
    {
        use crate::run_controls::{Action, Attempt, Identity, Outcome};
        for boundary in ["view", "background"] {
            for mode in [
                "same-shell",
                "gone",
                "reused",
                "another-agent",
                "unknown-session",
                "unavailable",
                "changed-target",
                "missing-pin",
                "save-failure",
            ] {
                let dir = tempfile::tempdir().unwrap();
                let h = hub(dir.path());
                let run = {
                    let mut store = h.store.lock().unwrap();
                    let project = store.create_project("P").unwrap();
                    let workstream = store.create_workstream(&project.id, "W").unwrap();
                    let run = store
                        .create_run(&workstream.id, "claude", "/tmp", "none")
                        .unwrap();
                    store
                        .update_run(&run.id, |r| {
                            r.status = RunStatus::Running;
                            r.pane_id = Some("w1:p1".into());
                            r.terminal_id = Some("original".into());
                            r.agent_session = Some("native".into());
                            r.native_approval_pending = true;
                            r.completed_ms = Some(1);
                            r.source_request_id = Some("retained-claim".into());
                            if mode == "missing-pin" {
                                r.agent_session = None;
                            }
                            r.control_actions.push(Attempt {
                                request_id: "uncertain-exit".into(),
                                action: Action::Exit,
                                identity: Identity::of(r, "unverified".into()),
                                method: "/exit".into(),
                                outcome: Outcome::Uncertain,
                                at_ms: 1,
                                detail: "Unknown delivery".into(),
                                owner_confirmed_running_ms: None,
                                observed_absent_ms: None,
                            });
                        })
                        .unwrap();
                    store
                        .ask_question(&run.id, "Retained question?", &[])
                        .unwrap();
                    if mode == "changed-target" {
                        store.data.local_herdr_target =
                            Some(crate::herdr::HerdrTarget::tui("other"));
                    }
                    store.data.runs[0].clone()
                };
                let mut pane: Pane = serde_json::from_value(serde_json::json!({"pane_id":"w1:p1","terminal_id":"original","agent_status":"unknown","focused":false})).unwrap();
                if mode == "reused" {
                    pane.terminal_id = Some("replacement".into());
                }
                if mode == "another-agent" {
                    pane.agent = Some("codex".into());
                }
                if mode == "unknown-session" {
                    pane.agent = Some("claude".into());
                }
                let panes = if mode == "unavailable" {
                    Err(HerdrError {
                        kind: "unavailable".into(),
                        message: "offline".into(),
                    })
                } else {
                    Ok(if mode == "gone" {
                        Vec::new()
                    } else {
                        vec![pane]
                    })
                };
                if mode == "save-failure" {
                    std::fs::remove_file(dir.path().join("state.json")).unwrap();
                    std::fs::create_dir(dir.path().join("state.json")).unwrap();
                }
                h.absences.with_gap_ms(0);
                if boundary == "background" {
                    // One absent snapshot is only pending; the second confirms.
                    h.record_attention_observation(LOCAL_HOST, &panes);
                    h.record_attention_observation(LOCAL_HOST, &panes);
                } else {
                    // Read-only GETs never record an exit, however often they repeat.
                    let _ = h.view(run.clone(), &panes).await;
                    let _ = h.view(run.clone(), &panes).await;
                }
                let stored = h.recorded_run(&run.id).unwrap();
                let exited = boundary == "background" && matches!(mode, "same-shell" | "gone");
                assert_eq!(stored.exited_ms.is_some(), exited, "{boundary}/{mode}");
                assert_eq!(
                    stored.control_actions[0].outcome == Outcome::Confirmed,
                    exited,
                    "{boundary}/{mode}"
                );
                assert!(
                    stored.native_approval_pending,
                    "Disappearance/unknown cannot answer a native request"
                );
                assert_eq!(stored.source_request_id.as_deref(), Some("retained-claim"));
                assert_eq!(
                    h.store.lock().unwrap().data.questions[0].status,
                    QuestionStatus::Waiting
                );
                if exited {
                    let summary: crate::run_list::RunSummary =
                        h.view(stored.clone(), &panes).await.into();
                    assert_eq!(
                        summary.verification.state,
                        crate::verify::VerificationState::Gone
                    );
                    assert_eq!(summary.exited_ms, stored.exited_ms);
                }
            }
        }
    }

    #[tokio::test]
    async fn settings_host_edits_replace_routes_without_rewriting_recorded_run_identity() {
        let dir = tempfile::tempdir().unwrap();
        let h = hub(dir.path());
        let run = {
            let mut store = h.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let w = store.create_workstream(&p.id, "W").unwrap();
            store.upsert_host("linux", "old-host").unwrap();
            store.set_host_pin("linux", Some("recorded-spoke")).unwrap();
            store.data.hosts[0].herdr_target = Some(crate::herdr::HerdrTarget::tui("remote"));
            store
                .create_run_on("linux", &w.id, "claude", "/tmp", "remote")
                .unwrap()
        };
        let mut config = crate::settings::Config::default();
        config.hosts.insert(
            "linux".into(),
            crate::settings::Host {
                target: "old-host".into(),
                herdr_target: Some(crate::herdr::HerdrTarget::tui("remote")),
            },
        );
        h.save_settings(0, config.clone()).await.unwrap();
        let old = h.remotes.lock().unwrap()["linux"].clone();
        let before = h.recorded_run(&run.id).unwrap();
        config.hosts.get_mut("linux").unwrap().target = "new-host".into();
        config.hosts.get_mut("linux").unwrap().herdr_target =
            Some(crate::herdr::HerdrTarget::tui("changed"));
        config.defaults.agent_kind = crate::state::AgentKind::Design;
        h.save_settings(1, config.clone()).await.unwrap();
        assert_eq!(h.recorded_run(&run.id).unwrap(), before);
        assert!(
            h.endpoint_for_run(&run).is_err(),
            "changed configured target refuses old run control"
        );
        assert!(!old.ping().await, "retired links cannot reconnect");
        assert_eq!(h.store.lock().unwrap().data.hosts[0].target, "new-host");
        assert_eq!(
            h.store.lock().unwrap().data.launch_defaults.agent_kind,
            crate::state::AgentKind::Design
        );
        config.hosts.clear();
        h.save_settings(2, config).await.unwrap();
        assert!(
            h.herdr_for("linux").is_err(),
            "removed hosts have no route fallback"
        );
        assert_eq!(
            h.recorded_run(&run.id).unwrap().spoke_id.as_deref(),
            Some("recorded-spoke")
        );
        let mut bad = crate::settings::Config::default();
        bad.project_auto_close.insert("deleted".into(), true);
        assert!(
            h.save_settings(3, bad).await.is_err(),
            "cannot create preferences for absent scopes"
        );
    }

    // ---- Archive of runs whose target cannot be verified (R12, synthetic) ----

    fn mode_script(mode: &str) -> &'static str {
        match mode {
            "down" => {
                "echo '{\"id\":\"cli:api:snapshot\",\"error\":{\"code\":\"server_not_running\",\"message\":\"no herdr server is running\"}}' >&2; exit 1"
            }
            "other" => "echo '{\"error\":{\"code\":\"boom\",\"message\":\"x\"}}' >&2; exit 1",
            "live" => {
                "echo '{\"panes\":[{\"pane_id\":\"w1:p1\",\"terminal_id\":\"t-demo\",\"agent\":\"claude\"}]}'"
            }
            _ => "echo '{\"panes\":[]}'",
        }
    }

    /// A hub whose current target is `current`, with a fixture `herdr` that logs
    /// every call and answers per session. The log is the proof of which calls ran.
    fn stale_hub(
        dir: &Path,
        current: &str,
        demo: &str,
        default: &str,
    ) -> (Arc<Hub>, std::path::PathBuf) {
        let log = dir.join("calls.log");
        let bin = dir.join("herdr");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$2\" in\n drover-demo) {} ;;\n default) {} ;;\n *) echo '{{\"panes\":[]}}' ;;\nesac\n",
                log.display(),
                mode_script(demo),
                mode_script(default)
            ),
        )
        .unwrap();
        let mut hub = hub(dir);
        {
            let mut store = hub.store.lock().unwrap();
            store.data.local_herdr_target = Some(crate::herdr::HerdrTarget::tui(current));
            store.save().unwrap();
        }
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, current);
        (hub, log)
    }

    fn stale_run(hub: &Hub, session: &str) -> (String, String) {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Stale").unwrap();
        let workstream = store.create_workstream(&project.id, "Runs").unwrap();
        let run = store
            .create_run(&workstream.id, "claude", "/tmp", session)
            .unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("t-demo".into());
            })
            .unwrap();
        (project.id, run.id)
    }

    fn calls(log: &Path) -> Vec<String> {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Every logged call is a read-only `api snapshot`: no agent, pane, tab or
    /// workspace call ever reaches either session. The recorded session is read once.
    fn assert_only_recorded_snapshots(log: &Path) {
        assert_only_snapshots(log);
        let recorded = calls(log)
            .iter()
            .filter(|c| c.starts_with("--session drover-demo"))
            .count();
        assert!(recorded <= 1, "{:?}", calls(log));
    }

    #[tokio::test]
    async fn stale_target_refuses_with_one_specific_blocker_and_never_calls_herdr() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, log) = stale_hub(dir.path(), "default", "down", "live");
        let (project, run) = stale_run(&hub, "drover-demo");
        let error = hub.archive_run(&run, true).await.unwrap_err().to_string();
        assert!(error.contains("Archive unverified"), "{error}");
        assert!(
            error.contains("drover-demo") && error.contains("default"),
            "{error}"
        );
        let workstream = hub.store.lock().unwrap().data.workstreams[0].id.clone();
        for scope in [
            crate::lifecycle::Scope::Workstream(workstream),
            crate::lifecycle::Scope::Project(project),
        ] {
            let blockers = hub.set_scope_archived(&scope, true, true).await.unwrap();
            assert_eq!(blockers.len(), 1, "{blockers:?}");
            assert_eq!(blockers[0].run_id, run);
            assert!(blockers[0].reason.contains("drover-demo"), "{blockers:?}");
            assert!(
                blockers[0].reason.contains("Archive unverified"),
                "{blockers:?}"
            );
        }
        // The replacement session reports a pane with the same IDs: it is only read.
        assert_only_snapshots(&log);
        assert!(!calls(&log).iter().any(|c| c.contains("drover-demo")));
        let view = hub
            .view(hub.recorded_run(&run).unwrap(), &Ok(Vec::new()))
            .await;
        let stale = view.stale.expect("stale notice without a failed attempt");
        assert_eq!(stale.kind, StaleKind::TargetChanged);
        assert_eq!(stale.recorded_session, "drover-demo");
        assert_eq!(stale.current_target, "default");
    }

    #[tokio::test]
    async fn archive_unverified_changes_records_only_and_reads_only_the_recorded_session() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, log) = stale_hub(dir.path(), "default", "down", "live");
        let (_, run) = stale_run(&hub, "drover-demo");
        let question = {
            let mut store = hub.store.lock().unwrap();
            let q = store.ask_question(&run, "keep?", &[]).unwrap();
            store.data.questions.iter_mut().for_each(|q| {
                q.status = QuestionStatus::Delivered;
            });
            q.id
        };
        let before = hub.recorded_run(&run).unwrap();
        let archived = hub.archive_run_unverified(&run).await.unwrap();
        assert!(archived.archived_ms.is_some());
        let mut unchanged = archived.clone();
        unchanged.archived_ms = None;
        assert_eq!(unchanged, before, "only the archive stamp changes");
        {
            let store = hub.store.lock().unwrap();
            let mark = &store.data.unverified_archives[&run];
            assert_eq!(mark.kind, "target_changed");
            assert_eq!(mark.recorded_session, "drover-demo");
            assert_eq!(mark.current_target, "default");
            assert_eq!(mark.probe, "recorded session not running");
            assert!(!archived.claim_abandoned);
            assert!(store.question(&question).is_some());
        }
        assert_only_recorded_snapshots(&log);
        assert_eq!(
            calls(&log)
                .iter()
                .filter(|c| c.starts_with("--session drover-demo"))
                .count(),
            1
        );
        // Restore re-imposes the blocker and keeps the unverified warning.
        let restored = hub
            .store
            .lock()
            .unwrap()
            .set_run_archived(&run, false, false)
            .unwrap();
        assert!(restored.archived_ms.is_none());
        let view = hub.view(restored, &Ok(Vec::new())).await;
        assert!(view.stale.is_some(), "blocker returns after Restore");
        assert_eq!(
            view.unverified_archive.unwrap().recorded_session,
            "drover-demo"
        );
        assert!(hub.archive_run(&run, true).await.is_err());
    }

    #[tokio::test]
    async fn archive_unverified_never_applies_when_a_live_matching_pane_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, log) = stale_hub(dir.path(), "default", "live", "live");
        let (project, run) = stale_run(&hub, "drover-demo");
        let error = hub
            .archive_run_unverified(&run)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("live pane"), "{error}");
        assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
        let blockers = hub
            .set_scope_archived_with(&crate::lifecycle::Scope::Project(project), true, true, true)
            .await
            .unwrap();
        assert_eq!(blockers.len(), 1, "{blockers:?}");
        assert!(blockers[0].reason.contains("live pane"), "{blockers:?}");
        assert!(hub
            .store
            .lock()
            .unwrap()
            .data
            .unverified_archives
            .is_empty());
        assert_only_snapshots(&log);
    }

    #[tokio::test]
    async fn a_current_but_unreachable_session_is_archived_only_for_server_not_running() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, _) = stale_hub(dir.path(), "default", "down", "down");
        let (_, run) = stale_run(&hub, "default");
        let archived = hub.archive_run_unverified(&run).await.unwrap();
        assert!(archived.archived_ms.is_some());
        {
            let store = hub.store.lock().unwrap();
            let mark = &store.data.unverified_archives[&run];
            assert_eq!(mark.kind, "session_unreachable");
            assert_eq!(mark.recorded_session, "default");
        }
        // Any other Herdr failure stays unknown: no acknowledgement covers it.
        let other = tempfile::tempdir().unwrap();
        let (hub, _) = stale_hub(other.path(), "default", "down", "other");
        let (_, run) = stale_run(&hub, "default");
        let error = hub
            .archive_run_unverified(&run)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("state is unknown"), "{error}");
        assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    }

    #[tokio::test]
    async fn remote_run_with_a_gone_spoke_is_archived_without_any_call() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, log) = stale_hub(dir.path(), "default", "live", "live");
        let (_, run) = stale_run(&hub, "drover-demo");
        hub.store
            .lock()
            .unwrap()
            .update_run(&run, |r| {
                r.host = "mac-mini".into();
                r.spoke_id = Some("spoke-old".into());
            })
            .unwrap();
        let view = hub
            .view(hub.recorded_run(&run).unwrap(), &Ok(Vec::new()))
            .await;
        let stale = view.stale.unwrap();
        assert_eq!(stale.kind, StaleKind::SpokeUnreachable);
        assert_eq!(stale.probe, "not checked: spoke unreachable");
        let archived = hub.archive_run_unverified(&run).await.unwrap();
        assert!(archived.archived_ms.is_some());
        let store = hub.store.lock().unwrap();
        assert_eq!(
            store.data.unverified_archives[&run].probe,
            "not checked: spoke unreachable"
        );
        drop(store);
        assert!(
            calls(&log).is_empty(),
            "no local or remote call: {:?}",
            calls(&log)
        );
    }

    #[tokio::test]
    async fn scope_archive_unverified_archives_stale_runs_but_a_live_run_still_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, log) = stale_hub(dir.path(), "default", "down", "live");
        let (project, stale) = stale_run(&hub, "drover-demo");
        let ws = hub.recorded_run(&stale).unwrap().workstream_id;
        let live = {
            let mut store = hub.store.lock().unwrap();
            let run = store.create_run(&ws, "claude", "/tmp", "default").unwrap();
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.pane_id = Some("w1:p1".into());
                    r.terminal_id = Some("t-demo".into());
                })
                .unwrap()
                .id
        };
        let scope = crate::lifecycle::Scope::Project(project);
        let blockers = hub
            .set_scope_archived_with(&scope, true, true, true)
            .await
            .unwrap();
        assert_eq!(blockers.len(), 1, "{blockers:?}");
        assert_eq!(blockers[0].run_id, live);
        assert!(hub.recorded_run(&stale).unwrap().archived_ms.is_none());
        // Without the live pane the whole scope archives, and the mark survives.
        hub.store
            .lock()
            .unwrap()
            .update_run(&live, |r| r.terminal_id = Some("t-other".into()))
            .unwrap();
        let std::result::Result::Ok(blockers) =
            hub.set_scope_archived_with(&scope, true, true, true).await
        else {
            panic!("scope archive failed")
        };
        // A different terminal in the current session is not this run's pane, but
        // still unreconciled: it keeps blocking, so nothing is archived yet.
        assert_eq!(blockers.len(), 1, "{blockers:?}");
        hub.store
            .lock()
            .unwrap()
            .update_run(&live, |r| {
                r.pane_id = None;
                r.terminal_id = Some("absent".into());
            })
            .unwrap();
        let blockers = hub
            .set_scope_archived_with(&scope, true, true, true)
            .await
            .unwrap();
        assert!(blockers.is_empty(), "{blockers:?}");
        let store = hub.store.lock().unwrap();
        assert!(store.data.unverified_archives.contains_key(&stale));
        assert!(!store.data.unverified_archives.contains_key(&live));
        assert!(store.data.runs.iter().all(|r| r.archived_ms.is_some()));
        drop(store);
        assert_only_snapshots(&log);
    }

    fn assert_only_snapshots(log: &Path) {
        for call in calls(log) {
            assert!(
                call == "--session drover-demo api snapshot"
                    || call == "--session default api snapshot",
                "{call}"
            );
        }
    }

    #[tokio::test]
    async fn an_acknowledgement_never_covers_open_questions() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, _) = stale_hub(dir.path(), "default", "down", "live");
        let (project, run) = stale_run(&hub, "drover-demo");
        hub.store
            .lock()
            .unwrap()
            .ask_question(&run, "still open?", &[])
            .unwrap();
        assert!(hub.archive_run_unverified(&run).await.is_err());
        let blockers = hub
            .set_scope_archived_with(&crate::lifecycle::Scope::Project(project), true, true, true)
            .await
            .unwrap();
        assert!(!blockers.is_empty());
        assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    }

    #[tokio::test]
    async fn deleting_an_unverified_archived_scope_lists_what_needs_separate_handling() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, log) = stale_hub(dir.path(), "default", "down", "live");
        let run = failed_map_run(&hub, "local");
        hub.store
            .lock()
            .unwrap()
            .update_run(&run, |r| {
                r.status = RunStatus::Running;
                r.herdr_target = Some(crate::herdr::HerdrTarget::tui("drover-demo"));
                r.herdr_session = "drover-demo".into();
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("t-demo".into());
            })
            .unwrap();
        let project = hub.store.lock().unwrap().data.projects[0].id.clone();
        let target = crate::deletion::Target::Project(project.clone());
        // Archive first, then delete: a stale scope cannot be deleted directly.
        assert!(hub.preview_deletion(&target).await.is_err());
        let blockers = hub
            .set_scope_archived_with(&crate::lifecycle::Scope::Project(project), true, true, true)
            .await
            .unwrap();
        assert!(blockers.is_empty(), "{blockers:?}");
        let preview = hub.preview_deletion(&target).await.unwrap();
        assert_eq!(preview.unverified_runs.len(), 1);
        assert_eq!(preview.unverified_runs[0].recorded_session, "drover-demo");
        assert_eq!(
            preview.held_claims.len(),
            1,
            "ticket claims are kept and listed"
        );
        assert_eq!(preview.held_claims[0].ticket, 1);
        hub.delete_records(&preview, &preview.confirmation)
            .await
            .unwrap();
        let store = hub.store.lock().unwrap();
        assert!(store.data.runs.is_empty() && store.data.unverified_archives.is_empty());
        drop(store);
        assert_only_snapshots(&log);
    }

    #[tokio::test]
    async fn the_ledger_records_sessions_and_probe_but_no_pane_contents() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, _) = stale_hub(dir.path(), "default", "down", "live");
        let (_, run) = stale_run(&hub, "drover-demo");
        let before = hub.store.lock().unwrap().data.clone();
        hub.archive_run_unverified(&run).await.unwrap();
        let after = hub.store.lock().unwrap().data.clone();
        let events = crate::ledger::changes(&before, &after);
        let event = events
            .iter()
            .find(|e| e.kind == "run_archived_unverified")
            .expect("unverified archive event");
        let outcome = event.outcome.as_deref().unwrap();
        assert!(
            outcome.contains("drover-demo") && outcome.contains("default"),
            "{outcome}"
        );
        assert!(
            outcome.contains("recorded session not running"),
            "{outcome}"
        );
        assert!(!events.iter().any(|e| e.kind == "run_archived"));
    }

    fn remote_link(hub: &Hub, id: &str, state: crate::host::HostState, target: Option<&str>) {
        let cfg = crate::host::RemoteConfig {
            id: id.into(),
            target: "unused".into(),
            ssh_bin: "/nonexistent".into(),
            remote_drover: "unused".into(),
            spoke_socket: None,
        };
        let status = crate::host::LinkStatus {
            herdr_target: target.map(HerdrTarget::tui),
            state,
            detail: String::new(),
            spoke_id: Some("spoke-old".into()),
            herdr_session: target.map(str::to_owned),
            last_seen_ms: Some(1),
            down_since_ms: None,
            outage: 0,
            dismissed_outage: None,
        };
        hub.remotes.lock().unwrap().insert(
            id.into(),
            Link::new(
                cfg,
                Some("spoke-old".into()),
                Some(status),
                Box::new(|_| Ok(())),
                Box::new(|_| Ok(())),
            ),
        );
    }

    fn remote_stale_run(hub: &Hub) -> String {
        let (_, run) = stale_run(hub, "drover-demo");
        hub.store
            .lock()
            .unwrap()
            .update_run(&run, |r| {
                r.host = "mac-mini".into();
                r.spoke_id = Some("spoke-old".into());
            })
            .unwrap();
        run
    }

    #[tokio::test]
    async fn the_scope_acknowledgement_covers_only_stale_runs_not_gone_unfinished_ones() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, _) = stale_hub(dir.path(), "default", "down", "empty");
        let (project, stale) = stale_run(&hub, "drover-demo");
        let ws = hub.recorded_run(&stale).unwrap().workstream_id;
        // Verified gone in the current session, but never reported completion.
        let gone = {
            let mut store = hub.store.lock().unwrap();
            let run = store.create_run(&ws, "claude", "/tmp", "default").unwrap();
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.pane_id = Some("w9:p9".into());
                    r.terminal_id = Some("gone".into());
                })
                .unwrap()
                .id
        };
        let scope = crate::lifecycle::Scope::Project(project);
        // The acknowledgement alone leaves the ordinary run's own guard in place.
        let blockers = hub
            .set_scope_archived_with(&scope, true, false, true)
            .await
            .unwrap();
        assert_eq!(blockers.len(), 1, "{blockers:?}");
        assert_eq!(blockers[0].run_id, gone);
        assert!(hub.recorded_run(&stale).unwrap().archived_ms.is_none());
        // With the owner's separate Archive anyway both archive; only the stale run is marked.
        let blockers = hub
            .set_scope_archived_with(&scope, true, true, true)
            .await
            .unwrap();
        assert!(blockers.is_empty(), "{blockers:?}");
        let store = hub.store.lock().unwrap();
        assert!(store.data.unverified_archives.contains_key(&stale));
        assert!(!store.data.unverified_archives.contains_key(&gone));
    }

    #[tokio::test]
    async fn a_recorded_session_error_other_than_server_not_running_blocks_unverified_archive() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, _) = stale_hub(dir.path(), "default", "other", "empty");
        let (project, run) = stale_run(&hub, "drover-demo");
        let error = hub.archive_run_unverified(&run).await.unwrap_err();
        assert!(error.to_string().contains("could not be read"), "{error:#}");
        assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
        let blockers = hub
            .set_scope_archived_with(&crate::lifecycle::Scope::Project(project), true, true, true)
            .await
            .unwrap();
        assert_eq!(blockers.len(), 1, "{blockers:?}");
        assert!(hub
            .store
            .lock()
            .unwrap()
            .data
            .unverified_archives
            .is_empty());
    }

    #[tokio::test]
    async fn only_a_gone_or_rebound_spoke_or_a_changed_connected_target_allows_remote_unverified_archive(
    ) {
        use crate::host::HostState::{Connected, Connecting};
        let dir = tempfile::tempdir().unwrap();
        let (hub, log) = stale_hub(dir.path(), "default", "live", "live");
        let run = remote_stale_run(&hub);
        // A momentary disconnect of the pinned spoke is not a gone spoke.
        remote_link(&hub, "mac-mini", Connecting, Some("drover-demo"));
        assert!(hub.archive_run_unverified(&run).await.is_err());
        // A connected spoke with no reported target proves nothing.
        remote_link(&hub, "mac-mini", Connected, None);
        assert!(hub.archive_run_unverified(&run).await.is_err());
        // A connected spoke on the same target is verifiable, not stale.
        remote_link(&hub, "mac-mini", Connected, Some("drover-demo"));
        assert!(hub.archive_run_unverified(&run).await.is_err());
        assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
        // A connected spoke now on another target is a changed target.
        remote_link(&hub, "mac-mini", Connected, Some("other-session"));
        let archived = hub.archive_run_unverified(&run).await.unwrap();
        assert!(archived.archived_ms.is_some());
        assert!(calls(&log).is_empty(), "no remote or local call");
    }

    #[tokio::test]
    async fn routes_that_could_reach_a_stale_run_never_address_the_replacement_session_pane() {
        // The replacement session `default` shows a pane with the stale run's IDs.
        let dir = tempfile::tempdir().unwrap();
        let (hub, log) = stale_hub(dir.path(), "default", "down", "live");
        let (_, run) = stale_run(&hub, "drover-demo");
        let question = hub
            .store
            .lock()
            .unwrap()
            .ask_question(&run, "open?", &[])
            .unwrap()
            .id;
        assert!(hub.focus(&run).await.is_err());
        assert!(hub.archive_run(&run, true).await.is_err());
        assert!(hub.dismiss_question(&question).await.is_err());
        let controls = hub.run_controls(&run).await;
        assert!(controls.map_or(true, |c| !c.exit.enabled && !c.interrupt.enabled));
        assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
        // Nothing but read-only snapshots ran: no agent, pane, tab or workspace call.
        assert_only_snapshots(&log);
        assert!(
            !calls(&log).iter().any(|c| c.contains("drover-demo")),
            "the recorded session is only read when the owner archives unverified"
        );
    }

    #[tokio::test]
    async fn deleting_an_unverified_archived_scope_needs_its_own_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, _) = stale_hub(dir.path(), "default", "down", "empty");
        let (project, run) = stale_run(&hub, "drover-demo");
        let scope = crate::lifecycle::Scope::Project(project.clone());
        assert!(hub
            .set_scope_archived_with(&scope, true, true, true)
            .await
            .unwrap()
            .is_empty());
        let preview = hub
            .preview_deletion(&crate::deletion::Target::Project(project))
            .await
            .unwrap();
        assert!(hub.delete_records(&preview, "wrong").await.is_err());
        assert!(hub.recorded_run(&run).is_ok(), "nothing was deleted");
        hub.delete_records(&preview, &preview.confirmation)
            .await
            .unwrap();
        assert!(hub.recorded_run(&run).is_err());
    }

    /// Enables the controls the real check refuses only for want of a native
    /// process proof, for the life of the guard.
    struct UnprovenControls;
    impl UnprovenControls {
        fn enabled() -> Self {
            super::ENABLE_UNPROVEN_CONTROLS.set(true);
            Self
        }
    }
    impl Drop for UnprovenControls {
        fn drop(&mut self) {
            super::ENABLE_UNPROVEN_CONTROLS.set(false);
        }
    }

    /// A hub with one verified run whose pane status and prompt failures the
    /// test controls through files next to a fixture `herdr` script.
    struct PromptRig {
        hub: Arc<Hub>,
        dir: tempfile::TempDir,
        run: String,
    }
    impl PromptRig {
        fn new(status: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let mut hub = hub(dir.path());
            let run = {
                let mut s = hub.store.lock().unwrap();
                let p = s.create_project("P").unwrap();
                let w = s.create_workstream(&p.id, "W").unwrap();
                let run = s.create_run(&w.id, "claude", "/tmp", "none").unwrap();
                s.update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.agent_session = Some("s0".into());
                    r.pane_id = Some("p0".into());
                    r.terminal_id = Some("t0".into());
                })
                .unwrap();
                run.id
            };
            let bin = dir.path().join("herdr");
            std::fs::write(
                &bin,
                format!(
                    "#!/bin/sh\nif [ \"$3 $4\" = 'api snapshot' ] && [ -e '{d}/closed' ]; then\n echo '{{\"panes\":[]}}'\nelif [ \"$3 $4\" = 'api snapshot' ]; then\n printf '{{\"panes\":[{{\"pane_id\":\"p0\",\"terminal_id\":\"t0\",\"agent\":\"claude\",\"agent_session\":\"s0\",\"agent_status\":\"%s\"}}]}}\\n' \"$(cat '{d}/status')\"\nelse\n echo \"$*\" >> '{d}/calls'\n [ \"$3 $4\" = 'pane close' ] && [ ! -e '{d}/fail' ] && touch '{d}/closed'\n echo \"ARGC=$# TEXT=$6\" >> '{d}/argv'\n [ -e '{d}/jam' ] && mkdir '{d}/state.json.tmp'\n [ -e '{d}/slow' ] && sleep 5\n [ -e '{d}/fail' ] && exit 3\n echo '{{}}'\nfi\n",
                    d = dir.path().display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
            Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
            let rig = Self { hub, dir, run };
            rig.status(status);
            rig
        }
        fn status(&self, status: &str) {
            std::fs::write(self.dir.path().join("status"), status).unwrap();
        }
        fn closes(&self) -> usize {
            std::fs::read_to_string(self.dir.path().join("calls"))
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains("pane close"))
                .count()
        }
        /// The run's Exit was observed: the agent is gone from its pane.
        fn confirm_exit(&self) {
            use crate::run_controls::{Action, Attempt, Identity, Outcome};
            self.hub
                .store
                .lock()
                .unwrap()
                .update_run(&self.run, |r| {
                    r.exited_ms = Some(crate::state::now_ms());
                    r.control_actions.push(Attempt {
                        request_id: "exit-1".into(),
                        action: Action::Exit,
                        identity: Identity::of(r, "v".into()),
                        method: "/exit".into(),
                        outcome: Outcome::Confirmed,
                        at_ms: 1,
                        detail: "Observed agent absence".into(),
                        owner_confirmed_running_ms: None,
                        observed_absent_ms: Some(1),
                    });
                })
                .unwrap();
        }
        fn fail_sends(&self) {
            std::fs::write(self.dir.path().join("fail"), "").unwrap();
        }
        fn sends(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.path().join("calls"))
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains("agent prompt"))
                .map(str::to_owned)
                .collect()
        }
        async fn send(&self, id: &str, text: &str) -> Result<Vec<crate::state::DeliveryView>> {
            match self.hub.queue_owner_prompt(&self.run, id, text).await? {
                Response::OwnerPrompts { owner_prompts, .. } => Ok(owner_prompts),
                _ => unreachable!(),
            }
        }
        fn states(&self) -> Vec<(String, DeliveryState)> {
            self.hub
                .store
                .lock()
                .unwrap()
                .deliveries_for(&self.run)
                .into_iter()
                .map(|d| (d.delivery.request_id, d.delivery.state))
                .collect()
        }
        /// Let the settle window after a submission pass without sleeping.
        fn settle(&self) {
            for d in &mut self.hub.store.lock().unwrap().data.deliveries {
                d.updated_ms = crate::state::now_ms() - 10_000;
            }
        }
    }

    #[tokio::test]
    async fn a_verified_exit_closes_the_pane_once_then_archives_the_run() {
        let rig = PromptRig::new("idle");
        rig.confirm_exit();
        rig.hub.finish_exits().await;
        let run = rig.hub.recorded_run(&rig.run).unwrap();
        assert_eq!(rig.closes(), 1);
        assert_eq!(
            run.exit_closure.as_ref().unwrap().pane,
            crate::state::PaneClose::Closed
        );
        assert!(run.archived_ms.is_some(), "archived after the pane closed");
        rig.hub.finish_exits().await;
        assert_eq!(rig.closes(), 1, "a pane is never closed twice");
    }

    #[tokio::test]
    async fn a_verified_exit_cancels_a_pending_auto_close_grace() {
        let rig = PromptRig::new("idle");
        rig.hub
            .store
            .lock()
            .unwrap()
            .update_run(&rig.run, |r| {
                r.auto_close.phase = crate::auto_close::Phase::Grace;
                r.auto_close.started_ms = Some(1);
                r.auto_close.deadline_ms = Some(61_000);
                r.auto_close.request_id = Some("auto_x".into());
            })
            .unwrap();
        rig.confirm_exit();
        rig.hub.finish_exits().await;
        let run = rig.hub.recorded_run(&rig.run).unwrap();
        assert_eq!(run.auto_close.phase, crate::auto_close::Phase::NotClosed);
        assert!(run.auto_close.deadline_ms.is_none());
        assert!(run.auto_close.request_id.is_none());
    }

    #[tokio::test]
    async fn an_unverified_exit_never_closes_a_pane() {
        let rig = PromptRig::new("idle");
        rig.hub
            .store
            .lock()
            .unwrap()
            .update_run(&rig.run, |r| {
                r.control_actions.push(crate::run_controls::Attempt {
                    request_id: "exit-1".into(),
                    action: crate::run_controls::Action::Exit,
                    identity: crate::run_controls::Identity::of(r, "v".into()),
                    method: "/exit".into(),
                    outcome: crate::run_controls::Outcome::Submitted,
                    at_ms: 1,
                    detail: "submitted".into(),
                    owner_confirmed_running_ms: None,
                    observed_absent_ms: None,
                });
            })
            .unwrap();
        rig.hub.finish_exits().await;
        assert_eq!(rig.closes(), 0);
        assert!(rig
            .hub
            .recorded_run(&rig.run)
            .unwrap()
            .exit_closure
            .is_none());
    }

    #[tokio::test]
    async fn a_failed_pane_close_is_journaled_never_retried_and_keeps_the_run_closed() {
        let rig = PromptRig::new("idle");
        rig.confirm_exit();
        rig.fail_sends();
        rig.hub.finish_exits().await;
        rig.hub.finish_exits().await;
        let run = rig.hub.recorded_run(&rig.run).unwrap();
        assert_eq!(rig.closes(), 1, "no retry");
        let closure = run.exit_closure.clone().unwrap();
        assert_eq!(closure.pane, crate::state::PaneClose::Failed);
        assert!(closure.archive_blocked.unwrap().contains("Pane still open"));
        assert!(run.archived_ms.is_none());
        assert!(run.closed_by_exit());
    }

    #[tokio::test]
    async fn an_archive_blocker_leaves_the_exited_run_unarchived_with_its_reason() {
        let rig = PromptRig::new("idle");
        rig.confirm_exit();
        rig.hub
            .store
            .lock()
            .unwrap()
            .ask_question(&rig.run, "Which?", &[])
            .unwrap();
        rig.hub.finish_exits().await;
        let run = rig.hub.recorded_run(&rig.run).unwrap();
        assert_eq!(rig.closes(), 1, "the pane still closes");
        assert!(run.archived_ms.is_none());
        let closure = run.exit_closure.unwrap();
        assert_eq!(closure.pane, crate::state::PaneClose::Closed);
        assert!(closure.archive_blocked.unwrap().contains("questions"));
    }

    #[tokio::test]
    async fn an_archived_unverified_run_stays_archived_and_loses_its_unverified_mark() {
        let rig = PromptRig::new("idle");
        rig.hub
            .store
            .lock()
            .unwrap()
            .set_run_archived_unverified(
                &rig.run,
                true,
                true,
                Some(crate::state::UnverifiedArchive {
                    kind: "target_changed".into(),
                    recorded_session: "x".into(),
                    current_target: "y".into(),
                    probe: "z".into(),
                    at_ms: 1,
                }),
            )
            .unwrap();
        rig.confirm_exit();
        rig.hub.finish_exits().await;
        let store = rig.hub.store.lock().unwrap();
        assert_eq!(rig.closes(), 1);
        assert!(store.data.runs[0].archived_ms.is_some());
        assert!(store.data.unverified_archives.is_empty());
    }

    #[tokio::test]
    async fn a_verified_idle_run_sends_once_and_a_duplicate_request_returns_the_record() {
        let rig = PromptRig::new("idle");
        let first = rig.send("req-1", "do the thing").await.unwrap();
        assert_eq!(first[0].state, DeliveryState::Submitted);
        assert_eq!(first[0].origin, crate::state::DeliveryOrigin::Owner);
        let again = rig.send("req-1", "do the thing").await.unwrap();
        assert_eq!(again.len(), 1);
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.sends().len(), 1, "attempted input is never repeated");
        assert!(rig.send("req-1", "something else").await.is_err());
        assert_eq!(rig.states(), [("req-1".into(), DeliveryState::Submitted)]);
    }

    #[tokio::test]
    async fn a_busy_run_queues_and_a_turn_start_is_the_only_delivery_evidence() {
        let rig = PromptRig::new("working");
        let queued = rig.send("req-1", "later").await.unwrap();
        assert_eq!(queued[0].state, DeliveryState::Queued);
        assert!(rig.sends().is_empty());
        rig.status("idle");
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(
            rig.states()[0].1,
            DeliveryState::Submitted,
            "idle proves nothing"
        );
        rig.status("working");
        rig.settle();
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.states()[0].1, DeliveryState::Delivered);
    }

    #[tokio::test]
    async fn only_the_head_is_attempted_and_a_submitted_head_holds_the_queue() {
        let rig = PromptRig::new("working");
        for n in 1..=3 {
            rig.send(&format!("req-{n}"), &format!("prompt {n}"))
                .await
                .unwrap();
        }
        rig.status("idle");
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.sends().len(), 1);
        assert!(rig.sends()[0].ends_with("prompt 1"));
        // Receipt is unconfirmed, so the next prompt waits however long the pane reads idle.
        for _ in 0..3 {
            rig.settle();
            rig.hub.deliver_owner_prompts().await;
        }
        assert_eq!(rig.sends().len(), 1, "a submitted head holds the queue");
        rig.status("working");
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.states()[0].1, DeliveryState::Delivered);
        rig.status("idle");
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.sends().len(), 1, "the settle window is a minimum gap");
        rig.settle();
        rig.hub.deliver_owner_prompts().await;
        assert!(rig.sends()[1].ends_with("prompt 2"));
        assert_eq!(
            rig.states().iter().map(|s| s.1).collect::<Vec<_>>(),
            [
                DeliveryState::Delivered,
                DeliveryState::Submitted,
                DeliveryState::Queued
            ]
        );
    }

    #[tokio::test]
    async fn an_unobserved_submission_becomes_unknown_after_sixty_seconds_and_needs_a_dismissal() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "one").await.unwrap();
        rig.send("req-2", "two").await.unwrap();
        rig.status("idle");
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
        rig.hub.store.lock().unwrap().data.deliveries[0].updated_ms =
            crate::state::now_ms() - 30_000;
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
        rig.hub.store.lock().unwrap().data.deliveries[0].updated_ms =
            crate::state::now_ms() - 61_000;
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.states()[0].1, DeliveryState::Unknown);
        assert!(rig
            .hub
            .store
            .lock()
            .unwrap()
            .data
            .unresolved_prompt(&rig.run));
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(
            rig.sends().len(),
            1,
            "an expired submission is never resent and blocks the next"
        );
        rig.hub
            .store
            .lock()
            .unwrap()
            .drop_delivery(&rig.run, "req-1")
            .unwrap();
        rig.settle();
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.states()[1].1, DeliveryState::Submitted);
    }

    #[tokio::test]
    async fn dropping_the_request_mid_send_leaves_unknown_never_submitting() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "slow one").await.unwrap();
        rig.status("idle");
        std::fs::write(rig.dir.path().join("slow"), "").unwrap();
        let cancelled = tokio::time::timeout(
            Duration::from_millis(700),
            rig.hub.deliver_owner_prompt(&rig.run),
        )
        .await;
        assert!(cancelled.is_err(), "the send was still in flight");
        let record = rig.hub.store.lock().unwrap().delivery("req-1").unwrap();
        assert_eq!(record.state, DeliveryState::Unknown, "{}", record.detail);
        assert!(rig
            .hub
            .store
            .lock()
            .unwrap()
            .data
            .unresolved_prompt(&rig.run));
    }

    #[tokio::test]
    async fn a_failed_save_after_a_send_never_leaves_submitting_in_memory() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        rig.status("idle");
        std::fs::write(rig.dir.path().join("jam"), "").unwrap();
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.sends().len(), 1);
        let state = rig
            .hub
            .store
            .lock()
            .unwrap()
            .delivery("req-1")
            .unwrap()
            .state;
        assert_eq!(
            state,
            DeliveryState::Submitted,
            "the outcome is kept in memory"
        );
        std::fs::remove_dir(rig.dir.path().join("state.json.tmp")).unwrap();
        rig.hub.store.lock().unwrap().save().unwrap();
        let disk = Store::open(rig.dir.path().join("state.json")).unwrap();
        assert_eq!(
            disk.delivery("req-1").unwrap().state,
            DeliveryState::Submitted
        );
    }

    #[tokio::test]
    async fn the_owner_endpoint_never_edits_or_drops_another_origins_record() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        let mut store = rig.hub.store.lock().unwrap();
        for origin in [
            crate::state::DeliveryOrigin::Agent,
            crate::state::DeliveryOrigin::Event,
            crate::state::DeliveryOrigin::Handoff,
        ] {
            store.data.deliveries[0].origin = origin;
            assert!(store.edit_delivery(&rig.run, "req-1", "y").is_err());
            assert!(store.drop_delivery(&rig.run, "req-1").is_err());
            assert_eq!(store.data.deliveries[0].content, "x");
            assert_eq!(store.data.deliveries[0].state, DeliveryState::Queued);
        }
    }

    #[tokio::test]
    async fn a_failed_save_rolls_back_an_edit_text_revision_and_hold() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        let jam = rig.dir.path().join("state.json.tmp");
        std::fs::create_dir(&jam).unwrap();
        let mut store = rig.hub.store.lock().unwrap();
        assert!(store.edit_delivery(&rig.run, "req-1", "y").is_err());
        assert_eq!(store.data.deliveries[0].content, "x");
        assert!(
            store.data.delivery_edits.is_empty(),
            "no revision or hold is left"
        );
        assert_eq!(store.deliveries_for(&rig.run)[0].revision, 0);
        std::fs::remove_dir(&jam).unwrap();
        assert_eq!(
            store
                .edit_delivery(&rig.run, "req-1", "y")
                .unwrap()
                .revision,
            1
        );
    }

    #[tokio::test]
    async fn a_body_starting_with_a_dash_is_one_exact_argument_and_control_characters_are_refused()
    {
        let rig = PromptRig::new("working");
        rig.send("req-1", "-x --wait --until idle").await.unwrap();
        rig.status("idle");
        rig.hub.deliver_owner_prompts().await;
        let argv = std::fs::read_to_string(rig.dir.path().join("argv")).unwrap();
        assert_eq!(argv.trim(), "ARGC=6 TEXT=-x --wait --until idle");
        let calls = std::fs::read_to_string(rig.dir.path().join("calls")).unwrap();
        assert!(
            !calls.contains(" -- "),
            "herdr rejects `--` before the text: {calls}"
        );
        for bad in ["a\u{1b}[31m", "a\rb", "a\u{7f}", "a\u{0}b", "a\u{85}b"] {
            let error = rig.send("req-bad", bad).await.unwrap_err().to_string();
            assert!(error.contains("control"), "{bad:?}: {error}");
        }
        rig.send("req-2", "two\nlines\tand a tab").await.unwrap();
    }

    #[tokio::test]
    async fn terminal_records_are_capped_per_run_and_live_ones_are_never_pruned() {
        let rig = PromptRig::new("working");
        rig.send("live-queued", "q").await.unwrap();
        {
            let mut store = rig.hub.store.lock().unwrap();
            let template = store.delivery("live-queued").unwrap();
            for n in 0..30 {
                let mut d = template.clone();
                d.request_id = format!("old-{n:02}");
                d.state = if n % 2 == 0 {
                    DeliveryState::Delivered
                } else {
                    DeliveryState::Dropped
                };
                store.data.deliveries.push(d);
            }
            let mut unknown = template.clone();
            unknown.request_id = "live-unknown".into();
            unknown.state = DeliveryState::Unknown;
            store.data.deliveries.insert(0, unknown);
            let mut submitted = template.clone();
            submitted.request_id = "live-submitted".into();
            submitted.state = DeliveryState::Submitted;
            store.data.deliveries.insert(0, submitted);
            store.save().unwrap();
        }
        let all = rig.hub.store.lock().unwrap().deliveries_for(&rig.run);
        let terminal: Vec<_> = all
            .iter()
            .filter(|d| matches!(d.state, DeliveryState::Delivered | DeliveryState::Dropped))
            .map(|d| d.request_id.as_str())
            .collect();
        assert_eq!(terminal.len(), crate::state::DELIVERY_TERMINAL_CAP);
        assert_eq!(terminal.last(), Some(&"old-29"), "the newest are kept");
        assert!(!terminal.contains(&"old-00"), "the oldest go first");
        for live in ["live-queued", "live-unknown", "live-submitted"] {
            assert!(all.iter().any(|d| d.request_id == live), "{live} survived");
        }
    }

    #[tokio::test]
    async fn an_unknown_owner_prompt_blocks_saved_answer_wakes() {
        let rig = PromptRig::new("working");
        let run = rig.hub.recorded_run(&rig.run).unwrap();
        assert!(rig.hub.wake_eligible(&run));
        rig.send("req-1", "x").await.unwrap();
        rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Unknown;
        assert!(
            !rig.hub.wake_eligible(&run),
            "no typing into a pane with uncertain owner input"
        );
    }

    #[tokio::test]
    async fn a_delivered_prompt_is_not_expired_while_a_control_suppresses_wakes() {
        use crate::run_controls::{Action, Attempt, Identity, Outcome};
        let rig = PromptRig::new("idle");
        rig.send("req-1", "x").await.unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .update_run(&rig.run, |r| {
                r.control_actions.push(Attempt {
                    request_id: "c".into(),
                    action: Action::Exit,
                    identity: Identity::of(r, "unverified".into()),
                    method: "/exit".into(),
                    outcome: Outcome::Uncertain,
                    at_ms: 1,
                    detail: "Unknown delivery".into(),
                    owner_confirmed_running_ms: None,
                    observed_absent_ms: None,
                });
            })
            .unwrap();
        rig.status("working");
        rig.hub.store.lock().unwrap().data.deliveries[0].updated_ms =
            crate::state::now_ms() - 61_000;
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(
            rig.states()[0].1,
            DeliveryState::Delivered,
            "a seen turn is delivery evidence even with an unsettled control"
        );
    }

    /// A submitted prompt, then a run edit, then a record age.
    async fn submitted_then(
        edit: impl FnOnce(&mut Run),
        age_ms: u64,
    ) -> (PromptRig, DeliveryState) {
        let rig = PromptRig::new("idle");
        rig.send("req-1", "x").await.unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .update_run(&rig.run, edit)
            .unwrap();
        rig.hub.store.lock().unwrap().data.deliveries[0].updated_ms =
            crate::state::now_ms() - age_ms;
        rig.hub.deliver_owner_prompts().await;
        let state = rig.states()[0].1;
        (rig, state)
    }

    #[tokio::test]
    async fn expiry_does_not_run_while_the_pane_is_merely_unobservable_for_a_while() {
        let (_rig, state) = submitted_then(|r| r.herdr_session = "other".into(), 61_000).await;
        assert_eq!(
            state,
            DeliveryState::Submitted,
            "the 60 s clock runs only while the pane is observed"
        );
    }

    #[tokio::test]
    async fn a_submitted_prompt_has_a_wall_clock_cap_without_observation() {
        let (rig, state) = submitted_then(|r| r.herdr_session = "other".into(), 11 * 60_000).await;
        assert_eq!(state, DeliveryState::Unknown);
        assert_eq!(rig.sends().len(), 1);
    }

    #[tokio::test]
    async fn a_reused_terminal_settles_a_submitted_prompt_as_unknown_at_once() {
        let (_rig, state) = submitted_then(|r| r.terminal_id = Some("t-other".into()), 1_000).await;
        assert_eq!(state, DeliveryState::Unknown);
    }

    #[tokio::test]
    async fn a_gone_terminal_settles_a_submitted_prompt_as_unknown_at_once() {
        let (_rig, state) = submitted_then(
            |r| {
                r.pane_id = Some("p9".into());
                r.terminal_id = Some("t9".into());
            },
            1_000,
        )
        .await;
        assert_eq!(state, DeliveryState::Unknown);
    }

    #[tokio::test]
    async fn a_different_pane_id_settles_a_submitted_prompt_as_unknown_at_once() {
        let (_rig, state) = submitted_then(|r| r.pane_id = Some("p9".into()), 1_000).await;
        assert_eq!(state, DeliveryState::Unknown);
    }

    #[tokio::test]
    async fn editing_a_queued_prompt_keeps_its_place_revises_it_and_holds_the_head() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "first").await.unwrap();
        rig.send("req-2", "second").await.unwrap();
        let edited = rig
            .hub
            .store
            .lock()
            .unwrap()
            .edit_delivery(&rig.run, "req-1", "first, corrected")
            .unwrap();
        assert_eq!(edited.revision, 1);
        assert_eq!(edited.request_id, "req-1");
        assert_ne!(edited.content_hash, crate::sha256_hex(b"first"));
        let all = rig.hub.store.lock().unwrap().deliveries_for(&rig.run);
        assert_eq!(
            all.iter()
                .map(|d| d.request_id.as_str())
                .collect::<Vec<_>>(),
            ["req-1", "req-2"],
            "position is kept"
        );
        assert_eq!(
            all[1].revision, 0,
            "a prompt never edited shows no revision"
        );
        // The run goes idle at once, yet the edited head is held before it is claimed.
        rig.status("idle");
        rig.hub.deliver_owner_prompts().await;
        assert!(rig.sends().is_empty(), "held after an edit");
        rig.hub
            .store
            .lock()
            .unwrap()
            .data
            .delivery_edits
            .get_mut("req-1")
            .unwrap()
            .hold_until_ms = 0;
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.sends().len(), 1);
        assert!(
            rig.sends()[0].ends_with("first, corrected"),
            "{:?}",
            rig.sends()
        );
    }

    #[tokio::test]
    async fn an_edit_is_refused_once_the_send_claimed_the_prompt() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .claim_delivery(&rig.run, "req-1")
            .unwrap();
        let error = rig
            .hub
            .store
            .lock()
            .unwrap()
            .edit_delivery(&rig.run, "req-1", "y")
            .unwrap_err()
            .to_string();
        assert!(error.contains("Already sending"), "{error}");
        let delivery = rig.hub.store.lock().unwrap().delivery("req-1").unwrap();
        assert_eq!(delivery.content, "x", "the claimed text is untouched");
        assert!(rig.hub.store.lock().unwrap().data.delivery_edits.is_empty());
    }

    #[tokio::test]
    async fn an_edit_cannot_follow_a_claim_and_a_claim_cannot_skip_the_hold() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        let mut store = rig.hub.store.lock().unwrap();
        store.edit_delivery(&rig.run, "req-1", "y").unwrap();
        assert!(
            store.claim_delivery(&rig.run, "req-1").is_err(),
            "the hold applies to the claim itself"
        );
        store
            .data
            .delivery_edits
            .get_mut("req-1")
            .unwrap()
            .hold_until_ms = 0;
        let claimed = store.claim_delivery(&rig.run, "req-1").unwrap();
        assert_eq!(claimed.content, "y", "the claim sends the edited text");
        for state in [
            DeliveryState::Submitted,
            DeliveryState::Delivered,
            DeliveryState::Unknown,
        ] {
            store.data.deliveries[0].state = state;
            assert!(store.edit_delivery(&rig.run, "req-1", "z").is_err());
        }
        assert_eq!(store.data.deliveries[0].content, "y");
    }

    #[tokio::test]
    async fn only_queued_prompts_can_be_edited_and_the_text_rules_still_apply() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        let mut store = rig.hub.store.lock().unwrap();
        assert!(store.edit_delivery(&rig.run, "req-1", "  ").is_err());
        assert!(store
            .edit_delivery(&rig.run, "req-1", &"a".repeat(8 * 1024 + 1))
            .is_err());
        assert!(store
            .edit_delivery(&rig.run, "req-1", "a\u{1b}[31m")
            .is_err());
        assert!(store.edit_delivery(&rig.run, "nope", "ok").is_err());
        assert!(store.edit_delivery("other-run", "req-1", "ok").is_err());
        assert_eq!(store.data.deliveries[0].content, "x");
        assert!(
            store.data.delivery_edits.is_empty(),
            "a refusal changes nothing"
        );
        // The same text again is a no-op, so a retried edit adds no revision.
        let same = store.edit_delivery(&rig.run, "req-1", "x").unwrap();
        assert_eq!(same.revision, 0);
        store.edit_delivery(&rig.run, "req-1", "x2").unwrap();
        let again = store.edit_delivery(&rig.run, "req-1", "x2").unwrap();
        assert_eq!(again.revision, 1);
        store.edit_delivery(&rig.run, "req-1", "x3").unwrap();
        assert_eq!(store.deliveries_for(&rig.run)[0].revision, 2);
        store.drop_delivery(&rig.run, "req-1").unwrap();
        assert!(store.edit_delivery(&rig.run, "req-1", "x4").is_err());
        assert_eq!(store.data.deliveries[0].state, DeliveryState::Dropped);
    }

    #[tokio::test]
    async fn an_edit_survives_restart_and_never_reaches_the_ledger_text() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .edit_delivery(&rig.run, "req-1", "SECRET_EDIT")
            .unwrap();
        let reopened = crate::state::Store::open(crate::state::state_path(rig.dir.path())).unwrap();
        let view = reopened.deliveries_for(&rig.run);
        assert_eq!(view[0].revision, 1);
        assert_eq!(view[0].content, "SECRET_EDIT");
        let ledger = std::fs::read_dir(rig.dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("ledger"))
            .filter_map(|e| std::fs::read_to_string(e.path()).ok())
            .collect::<String>();
        assert!(!ledger.contains("SECRET_EDIT"));
    }

    #[tokio::test]
    async fn a_lost_reply_retry_of_the_original_text_returns_the_edited_record() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "ORIG_BODY_7").await.unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .edit_delivery(&rig.run, "req-1", "edited")
            .unwrap();
        // The client never saw the first reply and retries the original text.
        let again = rig.send("req-1", "ORIG_BODY_7").await.unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].content, "edited", "the record is unchanged");
        assert_eq!(again[0].revision, 1);
        // The edited text under the same ID is the existing record too.
        assert_eq!(rig.send("req-1", "edited").await.unwrap().len(), 1);
        // Text never sent under this ID is still refused.
        let error = rig.send("req-1", "something else").await.unwrap_err();
        assert!(error.to_string().contains("different prompt"), "{error}");
        assert!(rig.sends().is_empty());
        // No earlier body is kept: only a salted hash of the original.
        let state = std::fs::read_to_string(crate::state::state_path(rig.dir.path())).unwrap();
        assert!(!state.contains("ORIG_BODY_7"), "{state}");
    }

    #[tokio::test]
    async fn each_state_refuses_an_edit_with_its_own_reason() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        let mut store = rig.hub.store.lock().unwrap();
        for (state, want) in [
            (DeliveryState::Submitting, "Already sending"),
            (DeliveryState::Submitted, "Already sent"),
            (DeliveryState::Delivered, "Already sent"),
            (DeliveryState::Unknown, "dismiss it first"),
            (DeliveryState::Failed, "Nothing was sent"),
            (DeliveryState::Dropped, "was dropped"),
        ] {
            store.data.deliveries[0].state = state;
            let error = store
                .edit_delivery(&rig.run, "req-1", "y")
                .unwrap_err()
                .to_string();
            assert!(error.contains(want), "{state:?}: {error}");
        }
    }

    #[tokio::test]
    async fn dismissing_twice_returns_the_existing_record() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Unknown;
        let mut store = rig.hub.store.lock().unwrap();
        let first = store.drop_delivery(&rig.run, "req-1").unwrap();
        let again = store.drop_delivery(&rig.run, "req-1").unwrap();
        assert_eq!(first.dismissed_ms, again.dismissed_ms);
    }

    #[tokio::test]
    async fn an_exit_after_submission_settles_the_prompt_as_unknown_at_once() {
        let rig = PromptRig::new("idle");
        rig.send("req-1", "x").await.unwrap();
        rig.status("working");
        rig.hub
            .store
            .lock()
            .unwrap()
            .update_run(&rig.run, |r| r.exited_ms = Some(1))
            .unwrap();
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.states()[0].1, DeliveryState::Unknown);
        assert!(rig
            .hub
            .store
            .lock()
            .unwrap()
            .data
            .unresolved_prompt(&rig.run));
    }

    #[tokio::test]
    async fn a_snapshot_taken_before_the_submission_is_not_delivery_evidence() {
        let rig = PromptRig::new("idle");
        let before = crate::state::now_ms() - 5_000;
        rig.send("req-1", "x").await.unwrap();
        let run = rig.hub.recorded_run(&rig.run).unwrap();
        let panes: Vec<Pane> = serde_json::from_value(serde_json::json!([{"pane_id":"p0","terminal_id":"t0","agent":"claude","agent_session":"s0","agent_status":"working","focused":false}])).unwrap();
        rig.hub.observe_prompt_delivery(&run, &panes, before);
        assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
        rig.hub
            .observe_prompt_delivery(&run, &panes, crate::state::now_ms() + 1);
        assert_eq!(rig.states()[0].1, DeliveryState::Delivered);
    }

    #[tokio::test]
    async fn wakes_do_not_type_while_a_prompt_is_in_flight_or_settling() {
        let rig = PromptRig::new("idle");
        let run = rig.hub.recorded_run(&rig.run).unwrap();
        rig.send("req-1", "x").await.unwrap();
        assert!(!rig.hub.wake_eligible(&run), "submitted");
        rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Submitting;
        assert!(!rig.hub.wake_eligible(&run), "submitting");
        {
            let mut s = rig.hub.store.lock().unwrap();
            s.data.deliveries[0].state = DeliveryState::Delivered;
            s.data.deliveries[0].updated_ms = crate::state::now_ms();
        }
        assert!(!rig.hub.wake_eligible(&run), "inside the settle window");
        rig.settle();
        assert!(rig.hub.wake_eligible(&run), "after the settle window");
    }

    #[tokio::test]
    async fn a_queued_prompt_behind_a_wake_records_why_it_waits() {
        use crate::state::InputOutcome;
        let rig = PromptRig::new("idle");
        let question = rig
            .hub
            .store
            .lock()
            .unwrap()
            .ask_question(&rig.run, "Which?", &[])
            .unwrap()
            .id;
        rig.hub
            .store
            .lock()
            .unwrap()
            .enqueue_owner_prompt(&rig.run, "req-1", "go")
            .unwrap();
        let detail = || {
            rig.hub
                .store
                .lock()
                .unwrap()
                .delivery("req-1")
                .unwrap()
                .detail
        };
        // A wake still being typed: nothing is delivered, and the note says why.
        rig.hub
            .store
            .lock()
            .unwrap()
            .set_wake_outcome(&question, InputOutcome::Sending)
            .unwrap();
        rig.hub.deliver_owner_prompt(&rig.run).await;
        assert!(rig.sends().is_empty(), "the wake holds the prompt back");
        assert_eq!(rig.states()[0].1, DeliveryState::Queued);
        assert!(
            detail().contains("saved answer is being delivered"),
            "{}",
            detail()
        );
        // A different wait (the pane is busy) is still noted while a wake is
        // sending; and a typed wake inside its window notes the saved answer.
        rig.hub
            .store
            .lock()
            .unwrap()
            .set_wake_outcome(&question, InputOutcome::Submitted)
            .unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .note_delivery_wait(&rig.run, "req-1", "stale");
        rig.hub.deliver_owner_prompt(&rig.run).await;
        assert!(rig.sends().is_empty());
        assert!(
            detail().contains("saved answer is being delivered"),
            "{}",
            detail()
        );
        // Once the window has passed the prompt is delivered as before.
        rig.hub
            .store
            .lock()
            .unwrap()
            .backdate_wake_marker(&rig.run, crate::state::DELIVERY_SETTLE_MS);
        rig.hub.deliver_owner_prompt(&rig.run).await;
        assert_eq!(rig.sends().len(), 1);
    }

    #[tokio::test]
    async fn the_pane_wait_note_is_recorded_even_while_a_wake_is_sending() {
        use crate::state::InputOutcome;
        let rig = PromptRig::new("working");
        let question = rig
            .hub
            .store
            .lock()
            .unwrap()
            .ask_question(&rig.run, "Which?", &[])
            .unwrap()
            .id;
        rig.hub
            .store
            .lock()
            .unwrap()
            .enqueue_owner_prompt(&rig.run, "req-1", "go")
            .unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .set_wake_outcome(&question, InputOutcome::Sending)
            .unwrap();
        rig.hub
            .hold_owner_prompt(&rig.run, "Waiting for the run to be verified idle");
        let detail = rig
            .hub
            .store
            .lock()
            .unwrap()
            .delivery("req-1")
            .unwrap()
            .detail;
        assert_eq!(detail, "Waiting for the run to be verified idle");
    }

    #[tokio::test]
    async fn two_answered_questions_on_one_run_are_woken_a_settle_window_apart() {
        let rig = PromptRig::new("idle");
        let (first, second) = {
            let mut store = rig.hub.store.lock().unwrap();
            let mut ids = Vec::new();
            for n in 0..2 {
                let q = store.ask_question(&rig.run, &format!("Q{n}"), &[]).unwrap();
                store.answer_question(&q.id, "A").unwrap();
                store
                    .data
                    .questions
                    .iter_mut()
                    .find(|item| item.id == q.id)
                    .unwrap()
                    .answered_ms = Some(0);
                ids.push(q.id);
            }
            (ids[0].clone(), ids[1].clone())
        };
        let outcome = |id: &str| {
            rig.hub
                .store
                .lock()
                .unwrap()
                .question(id)
                .unwrap()
                .wake_outcome
        };
        rig.hub.wake_saved_answers().await;
        assert_eq!(outcome(&first), Some(InputOutcome::Submitted));
        assert_eq!(outcome(&second), None);
        // The second tick lands inside the window: no wake typed behind the first.
        rig.hub.wake_saved_answers().await;
        assert_eq!(outcome(&second), None, "inside the settle window");
        assert_eq!(rig.sends().len(), 1);
        rig.hub
            .store
            .lock()
            .unwrap()
            .backdate_wake_marker(&rig.run, crate::state::DELIVERY_SETTLE_MS);
        rig.hub.wake_saved_answers().await;
        assert_eq!(outcome(&second), Some(InputOutcome::Submitted));
        assert_eq!(rig.sends().len(), 2);
    }

    #[tokio::test]
    async fn a_dropped_send_still_settles_when_the_store_mutex_is_poisoned() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .claim_delivery(&rig.run, "req-1")
            .unwrap();
        let hub = rig.hub.clone();
        let _ = std::thread::spawn(move || {
            let _guard = hub.store.lock().unwrap();
            panic!("poison the store");
        })
        .join();
        assert!(rig.hub.store.is_poisoned());
        drop(PromptDelivery {
            store: &rig.hub.store,
            run_id: &rig.run,
            request_id: "req-1",
            armed: true,
        });
        let state = rig
            .hub
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .data
            .deliveries[0]
            .state;
        assert_eq!(state, DeliveryState::Unknown);
    }

    #[tokio::test]
    async fn content_hashes_are_salted_per_record_and_an_exited_run_is_refused_at_enqueue() {
        let rig = PromptRig::new("working");
        let a = rig.send("req-a", "yes").await.unwrap();
        let b = rig.send("req-b", "yes").await.unwrap();
        assert_ne!(
            a[0].content_hash, b[1].content_hash,
            "same text, different salt"
        );
        assert_ne!(
            a[0].content_hash,
            crate::sha256_hex(b"yes"),
            "no bare hash of a short prompt"
        );
        rig.hub
            .store
            .lock()
            .unwrap()
            .update_run(&rig.run, |r| r.exited_ms = Some(1))
            .unwrap();
        let error = rig
            .hub
            .store
            .lock()
            .unwrap()
            .enqueue_owner_prompt(&rig.run, "req-c", "z")
            .unwrap_err()
            .to_string();
        assert!(error.contains("exited"), "{error}");
    }

    #[tokio::test]
    async fn a_sixth_queued_prompt_is_refused_with_a_reason() {
        let rig = PromptRig::new("working");
        for n in 1..=5 {
            rig.send(&format!("req-{n}"), "x").await.unwrap();
        }
        let error = rig.send("req-6", "x").await.unwrap_err().to_string();
        assert!(error.contains("Queue full"), "{error}");
        assert_eq!(rig.states().len(), 5);
        let error = rig
            .send("req-7", &"y".repeat(crate::state::DELIVERY_MAX_BYTES + 1))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("limit"), "{error}");
        assert!(rig.send("req-8", "   ").await.is_err());
    }

    #[tokio::test]
    async fn a_native_approval_holds_the_queue_and_disables_new_sends() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "after approval").await.unwrap();
        rig.status("blocked");
        rig.hub.deliver_owner_prompts().await;
        assert!(
            rig.sends().is_empty(),
            "text is never sent into an approval"
        );
        let held = rig.hub.store.lock().unwrap().delivery("req-1").unwrap();
        assert!(held.detail.contains("native approval"), "{}", held.detail);
        let error = rig.send("req-2", "more").await.unwrap_err().to_string();
        assert!(error.contains("native approval"), "{error}");
        rig.status("idle");
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    }

    #[tokio::test]
    async fn an_unverifiable_pane_counts_as_busy() {
        let rig = PromptRig::new("idle");
        rig.hub
            .store
            .lock()
            .unwrap()
            .update_run(&rig.run, |r| r.terminal_id = Some("other".into()))
            .unwrap();
        let error = rig.send("req-1", "x").await.unwrap_err().to_string();
        assert!(error.contains("unverified"), "{error}");
        assert!(rig.sends().is_empty());
    }

    #[tokio::test]
    async fn exit_waits_for_the_whole_delivery_window_and_interrupt_only_while_typing() {
        let _controls = UnprovenControls::enabled();
        let rig = PromptRig::new("working");
        rig.send("req-1", "first").await.unwrap();
        rig.status("idle");
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
        let held = "owner prompt is being delivered";
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(
            controls.exit.reason.contains(held),
            "{}",
            controls.exit.reason
        );
        assert!(
            controls.interrupt.enabled,
            "Esc after Enter stops the turn just started: {}",
            controls.interrupt.reason
        );
        rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Submitting;
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        for capability in [&controls.exit, &controls.interrupt] {
            assert!(!capability.enabled);
            assert!(capability.reason.contains(held), "{}", capability.reason);
        }
        // Delivered under the settle window still holds Exit; past it the hold ends.
        {
            let mut store = rig.hub.store.lock().unwrap();
            let record = &mut store.data.deliveries[0];
            record.state = DeliveryState::Delivered;
            record.updated_ms = crate::state::now_ms();
        }
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(controls.exit.reason.contains(held));
        assert!(controls.interrupt.enabled, "{}", controls.interrupt.reason);
        rig.hub.store.lock().unwrap().data.deliveries[0].updated_ms =
            crate::state::now_ms() - crate::state::DELIVERY_SETTLE_MS - 1;
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(
            !controls.exit.reason.contains(held),
            "{}",
            controls.exit.reason
        );
    }

    #[tokio::test]
    async fn exit_stops_waiting_on_a_submitted_prompt_after_the_observation_bound() {
        let _controls = UnprovenControls::enabled();
        let held = "owner prompt is being delivered";
        let rig = PromptRig::new("idle");
        rig.send("req-1", "first").await.unwrap();
        assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
        let age = |ms: u64| {
            rig.hub.store.lock().unwrap().data.deliveries[0].updated_ms =
                crate::state::now_ms().saturating_sub(ms);
        };
        age(crate::state::DELIVERY_OBSERVE_MS - 5_000);
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(
            controls.exit.reason.contains(held),
            "{}",
            controls.exit.reason
        );
        age(crate::state::DELIVERY_OBSERVE_MS + 1_000);
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(
            !controls.exit.reason.contains(held),
            "{}",
            controls.exit.reason
        );
        assert!(controls.interrupt.enabled, "{}", controls.interrupt.reason);
        assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    }

    #[tokio::test]
    async fn a_delivery_hold_replaces_only_a_control_that_would_otherwise_be_enabled() {
        let held = "owner prompt is being delivered";
        let _controls = UnprovenControls::enabled();
        let rig = PromptRig::new("idle");
        // Nothing in flight: the control is the real (enabled) one.
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(controls.exit.enabled, "{}", controls.exit.reason);
        rig.send("req-1", "first").await.unwrap();
        assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(!controls.exit.enabled);
        assert!(
            controls.exit.reason.contains(held),
            "{}",
            controls.exit.reason
        );
        // An exited run keeps its real reason during a delivery.
        rig.hub
            .store
            .lock()
            .unwrap()
            .update_run(&rig.run, |r| r.exited_ms = Some(1))
            .unwrap();
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        for capability in [&controls.exit, &controls.interrupt] {
            assert!(
                capability.reason.contains("Agent exited"),
                "{}",
                capability.reason
            );
        }
        // An archived run refuses Interrupt; Exit alone reaches it, with the same proofs.
        rig.hub
            .store
            .lock()
            .unwrap()
            .update_run(&rig.run, |r| {
                r.exited_ms = None;
                r.archived_ms = Some(1);
            })
            .unwrap();
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(controls
            .interrupt
            .reason
            .contains("Restore this archived run"));
        assert!(
            !controls.exit.reason.contains("Restore this archived run"),
            "{}",
            controls.exit.reason
        );
        rig.hub
            .store
            .lock()
            .unwrap()
            .update_run(&rig.run, |r| {
                r.archived_ms = None;
                r.host = "elsewhere".into();
            })
            .unwrap();
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(
            controls.exit.reason.contains("Remote CLI control"),
            "{}",
            controls.exit.reason
        );
    }

    /// An idle rig run that reported success, with auto-close on for its project.
    fn auto_close_rig() -> PromptRig {
        let rig = PromptRig::new("idle");
        {
            let mut store = rig.hub.store.lock().unwrap();
            store
                .report_completion_outcome(
                    &rig.run,
                    "done",
                    true,
                    Some(crate::state::CompletionOutcome::Succeeded),
                )
                .unwrap();
        }
        let project = {
            let store = rig.hub.store.lock().unwrap();
            store.data.projects[0].id.clone()
        };
        let mut settings = rig.hub.settings.lock().unwrap();
        let view = settings.view();
        let mut config = view.stored;
        config.project_auto_close.insert(project, true);
        settings.save(view.revision, config).unwrap();
        drop(settings);
        rig
    }

    #[tokio::test]
    async fn a_typed_wake_holds_exit_for_the_window_and_interrupt_only_while_it_is_sending() {
        use crate::state::InputOutcome;
        let _controls = UnprovenControls::enabled();
        let rig = PromptRig::new("idle");
        let question = rig
            .hub
            .store
            .lock()
            .unwrap()
            .ask_question(&rig.run, "Which?", &[])
            .unwrap()
            .id;
        let held = "saved answer is being delivered";
        // Sending: input is being typed, so both wait.
        rig.hub
            .store
            .lock()
            .unwrap()
            .set_wake_outcome(&question, InputOutcome::Sending)
            .unwrap();
        let view = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(view.exit.reason.contains(held), "{}", view.exit.reason);
        assert!(
            view.interrupt.reason.contains(held),
            "{}",
            view.interrupt.reason
        );
        // Submitted and DeliveryUnknown (a send that errored may have typed):
        // Exit waits out the window, Interrupt is free.
        for outcome in [InputOutcome::Submitted, InputOutcome::DeliveryUnknown] {
            rig.hub
                .store
                .lock()
                .unwrap()
                .set_wake_outcome(&question, outcome)
                .unwrap();
            let view = rig.hub.run_controls_locked(&rig.run).await.unwrap();
            assert!(!view.exit.enabled, "{outcome:?}");
            assert!(view.exit.reason.contains(held), "{}", view.exit.reason);
            assert!(
                view.interrupt.enabled,
                "{outcome:?}: {}",
                view.interrupt.reason
            );
        }
        rig.hub
            .store
            .lock()
            .unwrap()
            .backdate_wake_marker(&rig.run, crate::state::DELIVERY_SETTLE_MS);
        let view = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(view.exit.enabled, "{}", view.exit.reason);
        assert!(view.interrupt.enabled);
    }

    #[tokio::test]
    async fn the_request_path_refuses_exit_while_input_is_in_flight() {
        use crate::run_controls::Action;
        let _controls = UnprovenControls::enabled();
        let rig = PromptRig::new("idle");
        let identity = rig
            .hub
            .run_controls_locked(&rig.run)
            .await
            .unwrap()
            .identity;
        rig.send("req-1", "first").await.unwrap();
        assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
        let refused = rig
            .hub
            .control_run(&rig.run, "exit-1", Action::Exit, identity.clone())
            .await
            .unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("owner prompt is being delivered"),
            "{refused}"
        );
        let run = rig.hub.recorded_run(&rig.run).unwrap();
        assert!(run.control_actions.is_empty(), "no intent was recorded");
        assert_eq!(rig.sends().len(), 1, "only the owner prompt was typed");
        // A typed saved-answer wake holds it for the same reason.
        rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Delivered;
        rig.settle();
        {
            let mut store = rig.hub.store.lock().unwrap();
            let q = store.ask_question(&rig.run, "Which?", &[]).unwrap();
            store
                .set_wake_outcome(&q.id, crate::state::InputOutcome::Submitted)
                .unwrap();
        }
        let refused = rig
            .hub
            .control_run(&rig.run, "exit-2", Action::Exit, identity.clone())
            .await
            .unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("saved answer is being delivered"),
            "{refused}"
        );
        assert!(rig
            .hub
            .recorded_run(&rig.run)
            .unwrap()
            .control_actions
            .is_empty());
        // Once everything has settled the request is admitted past the hold
        // (it is then refused for want of a native process proof, with an
        // intent recorded: the contrast that proves the hold did the refusing).
        rig.hub
            .store
            .lock()
            .unwrap()
            .backdate_wake_marker(&rig.run, crate::state::DELIVERY_SETTLE_MS);
        rig.hub
            .control_run(&rig.run, "exit-3", Action::Exit, identity)
            .await
            .unwrap();
        let run = rig.hub.recorded_run(&rig.run).unwrap();
        assert_eq!(run.control_actions.len(), 1);
        assert_eq!(rig.sends().len(), 1, "nothing typed without a native proof");
    }

    #[tokio::test]
    async fn the_request_path_refuses_interrupt_only_while_input_is_being_typed() {
        use crate::run_controls::Action;
        use crate::state::InputOutcome;
        let _controls = UnprovenControls::enabled();
        let rig = PromptRig::new("idle");
        let identity = rig
            .hub
            .run_controls_locked(&rig.run)
            .await
            .unwrap()
            .identity;
        rig.send("req-1", "first").await.unwrap();
        let intents = || {
            rig.hub
                .recorded_run(&rig.run)
                .unwrap()
                .control_actions
                .len()
        };
        let interrupt = |request: &'static str| {
            let identity = identity.clone();
            let rig = &rig;
            async move {
                rig.hub
                    .control_run(&rig.run, request, Action::Interrupt, identity)
                    .await
            }
        };
        // Submitting: the text is being typed, so Interrupt and Exit are refused.
        rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Submitting;
        let error = interrupt("int-1").await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("owner prompt is being delivered"),
            "{error}"
        );
        assert_eq!(intents(), 0, "no intent was recorded");
        let error = rig
            .hub
            .control_run(&rig.run, "exit-1", Action::Exit, identity.clone())
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("owner prompt is being delivered"),
            "{error}"
        );
        // A wake in Sending is the same.
        rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Delivered;
        rig.settle();
        let question = {
            let mut store = rig.hub.store.lock().unwrap();
            let q = store.ask_question(&rig.run, "Which?", &[]).unwrap();
            store
                .set_wake_outcome(&q.id, InputOutcome::Sending)
                .unwrap();
            q.id
        };
        let error = interrupt("int-2").await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("saved answer is being delivered"),
            "{error}"
        );
        assert_eq!(intents(), 0);
        // Submitted (owner prompt or wake): Esc is how the owner stops the turn.
        rig.hub
            .store
            .lock()
            .unwrap()
            .set_wake_outcome(&question, InputOutcome::Submitted)
            .unwrap();
        rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Submitted;
        interrupt("int-3").await.unwrap();
        assert_eq!(intents(), 1, "Interrupt was admitted while Submitted");
        // While Exit is still held for the window.
        let error = rig
            .hub
            .control_run(&rig.run, "exit-2", Action::Exit, identity)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("is being delivered"), "{error}");
    }

    #[tokio::test]
    async fn auto_close_execute_refuses_while_input_is_in_flight() {
        use crate::auto_close::Phase;
        let _controls = UnprovenControls::enabled();
        let rig = auto_close_rig();
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        let mut evaluation = rig
            .hub
            .auto_close_evaluation(&rig.run, Ok(None), Some(&controls))
            .unwrap();
        // This rig's run is ticketless; the test is about in-flight input, so admit it
        // past the map-ticket rule and leave every other rule as evaluated.
        for rule in &mut evaluation.rules {
            if rule.name == "ephemeral_ticket_run" {
                rule.passed = true;
            }
        }
        assert!(evaluation.eligible(), "{}", evaluation.reason());
        let started = {
            let mut store = rig.hub.store.lock().unwrap();
            let mut state = store.data.runs[0].auto_close.clone();
            state.observe(evaluation, crate::state::now_ms());
            assert_eq!(state.phase, Phase::Grace);
            let started = state.started_ms.unwrap();
            store.set_auto_close(&rig.run, state).unwrap();
            started
        };
        // A prompt is submitted after the grace began.
        rig.send("req-1", "first").await.unwrap();
        assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
        let refused = rig
            .hub
            .auto_close_execute(&rig.run, started)
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("Auto-close eligibility"),
            "the evaluation itself fails the input rule: {refused}"
        );
        let run = rig.hub.recorded_run(&rig.run).unwrap();
        assert_ne!(run.auto_close.phase, Phase::Closing);
        let recorded = run.auto_close.evaluation.as_ref().unwrap();
        for name in ["input", "verified_exit"] {
            let rule = recorded.rules.iter().find(|r| r.name == name).unwrap();
            assert!(!rule.passed, "{name} is held while the prompt is in flight");
        }
        assert!(run.control_actions.is_empty());
        assert_eq!(rig.sends().len(), 1, "no /exit was typed");
    }

    #[tokio::test]
    async fn an_uncertain_send_is_never_retried_and_holds_later_prompts_until_dismissed() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "first").await.unwrap();
        rig.send("req-2", "second").await.unwrap();
        rig.status("idle");
        rig.fail_sends();
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.states()[0].1, DeliveryState::Unknown);
        for _ in 0..3 {
            rig.settle();
            rig.hub.deliver_owner_prompts().await;
        }
        assert_eq!(
            rig.sends().len(),
            1,
            "an unknown head is never retried and blocks the next"
        );
        assert_eq!(rig.states()[1].1, DeliveryState::Queued);
        // The existing uncertain-input attention condition applies.
        assert!(rig
            .hub
            .store
            .lock()
            .unwrap()
            .data
            .unresolved_prompt(&rig.run));
        let gate = rig.hub.prompt_gate(
            &rig.hub.recorded_run(&rig.run).unwrap(),
            &rig.hub.host_panes(LOCAL_HOST).await,
        );
        assert!(
            !gate.enabled && gate.reason.contains("uncertain"),
            "{}",
            gate.reason
        );
        let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(!controls.exit.enabled && !controls.interrupt.enabled);
        let archive = rig
            .hub
            .store
            .lock()
            .unwrap()
            .set_run_archived(&rig.run, true, false);
        assert!(archive.is_err(), "unknown input blocks archiving");
        // Dismissing keeps the evidence and lets the next prompt go.
        std::fs::remove_file(rig.dir.path().join("fail")).unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .drop_delivery(&rig.run, "req-1")
            .unwrap();
        assert_eq!(rig.states()[0].1, DeliveryState::Unknown);
        rig.hub.deliver_owner_prompts().await;
        assert_eq!(rig.states()[1].1, DeliveryState::Submitted);
    }

    #[tokio::test]
    async fn an_edit_or_drop_loses_to_a_send_that_already_claimed_the_prompt() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .claim_delivery(&rig.run, "req-1")
            .unwrap();
        let error = rig
            .hub
            .store
            .lock()
            .unwrap()
            .drop_delivery(&rig.run, "req-1")
            .unwrap_err()
            .to_string();
        assert!(error.contains("Already sending"), "{error}");
        let again = rig
            .hub
            .store
            .lock()
            .unwrap()
            .claim_delivery(&rig.run, "req-1");
        assert!(again.is_err(), "a claimed prompt cannot be claimed twice");
    }

    #[tokio::test]
    async fn a_queued_prompt_can_be_dropped_and_is_never_sent() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .drop_delivery(&rig.run, "req-1")
            .unwrap();
        rig.status("idle");
        rig.hub.deliver_owner_prompts().await;
        assert!(rig.sends().is_empty());
        assert_eq!(rig.states()[0].1, DeliveryState::Dropped);
    }

    #[tokio::test]
    async fn an_exited_run_fails_its_queue_with_proof_nothing_was_sent() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "x").await.unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .update_run(&rig.run, |r| r.exited_ms = Some(1))
            .unwrap();
        rig.hub.deliver_owner_prompts().await;
        let record = rig.hub.store.lock().unwrap().delivery("req-1").unwrap();
        assert_eq!(record.state, DeliveryState::Failed);
        assert!(record.detail.contains("nothing was sent"));
    }

    #[tokio::test]
    async fn bodies_appear_only_in_run_detail_never_in_summaries_or_the_ledger() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "SECRET-BODY-TEXT").await.unwrap();
        rig.status("idle");
        rig.hub.deliver_owner_prompts().await;
        let run = rig.hub.recorded_run(&rig.run).unwrap();
        let panes = rig.hub.host_panes(&run.host).await;
        let summary = serde_json::to_string(&crate::run_list::RunSummary::from(
            rig.hub.view(run.clone(), &panes).await,
        ))
        .unwrap();
        assert!(!summary.contains("SECRET-BODY-TEXT"));
        let plain = serde_json::to_string(&rig.hub.view(run, &panes).await).unwrap();
        assert!(
            !plain.contains("SECRET-BODY-TEXT"),
            "only detail carries bodies"
        );
        let ledger = rig.hub.store.lock().unwrap().ledger_events().unwrap();
        let text = serde_json::to_string(&ledger).unwrap();
        assert!(!text.contains("SECRET-BODY-TEXT"));
        let events: Vec<_> = ledger.iter().filter(|e| e.kind == "owner_prompt").collect();
        assert!(events.len() >= 2, "queued and submitted are both recorded");
        let hash = rig
            .hub
            .store
            .lock()
            .unwrap()
            .delivery("req-1")
            .unwrap()
            .content_hash;
        assert_ne!(hash, crate::sha256_hex(b"SECRET-BODY-TEXT"));
        assert!(events
            .iter()
            .all(|e| e.reference.as_deref() == Some("req-1")
                && e.actor
                    == if e.outcome.as_deref().unwrap().starts_with("queued") {
                        "owner"
                    } else {
                        "hub"
                    }
                && e.outcome.as_deref().unwrap().contains(&hash)));
        let detail = rig.hub.owner_prompts(&rig.run).await.unwrap();
        assert!(serde_json::to_string(&detail)
            .unwrap()
            .contains("SECRET-BODY-TEXT"));
    }

    #[tokio::test]
    async fn the_owner_endpoint_cannot_create_other_origins() {
        let rig = PromptRig::new("working");
        let queued = rig.send("req-1", "x").await.unwrap();
        assert_eq!(queued[0].origin, crate::state::DeliveryOrigin::Owner);
        let body = serde_json::json!({"op":"queue_owner_prompt","run_id":rig.run,"request_id":"r","content":"x","origin":"agent"});
        let parsed: Request = serde_json::from_value(body).unwrap();
        let Request::QueueOwnerPrompt { .. } = parsed else {
            panic!()
        };
        // An extra origin field is ignored: the record is still an owner record.
        let record = rig
            .hub
            .store
            .lock()
            .unwrap()
            .enqueue_owner_prompt(&rig.run, "r", "x")
            .unwrap();
        assert_eq!(record.origin, crate::state::DeliveryOrigin::Owner);
    }

    #[tokio::test]
    async fn restart_resumes_queued_and_turns_submitting_into_unknown() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "a").await.unwrap();
        rig.send("req-2", "b").await.unwrap();
        rig.hub
            .store
            .lock()
            .unwrap()
            .claim_delivery(&rig.run, "req-1")
            .unwrap();
        let reopened = Store::open(rig.dir.path().join("state.json")).unwrap();
        let states: Vec<_> = reopened
            .deliveries_for(&rig.run)
            .iter()
            .map(|d| d.state)
            .collect();
        assert_eq!(states, [DeliveryState::Unknown, DeliveryState::Queued]);
        assert!(reopened.data.unresolved_prompt(&rig.run));
        assert!(
            reopened.next_deliverable(&rig.run, u64::MAX).is_none(),
            "attempted input is never re-sent"
        );
    }

    #[tokio::test]
    async fn prompt_records_follow_run_deletion() {
        let rig = PromptRig::new("working");
        rig.send("req-1", "a").await.unwrap();
        let mut store = rig.hub.store.lock().unwrap();
        store.data.runs.retain(|r| r.id != rig.run);
        store.save().unwrap();
        assert!(store.data.deliveries.is_empty());
    }

    #[tokio::test]
    async fn placement_names_why_grouping_does_not_apply_without_calling_herdr() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let mut run = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let w = store.create_workstream(&p.id, "W").unwrap();
            store.create_run(&w.id, "claude", "/tmp", "none").unwrap()
        };
        // The Herdr binary does not exist: any call to it would be an
        // `unavailable` refusal, not the reasons asserted here.
        let herdr = Herdr::Local(hub.herdr.clone());
        run.workstream_id = "workstream_gone".into();
        match hub.workspace_placement(&run, &herdr).await {
            Placement::Ungrouped(reason) => assert_eq!(reason, "the run has no workstream"),
            _ => panic!("a run with no workstream keeps today's placement"),
        }
        run.herdr_target = Some(crate::herdr::HerdrTarget {
            backend: crate::herdr::HerdrBackend::Core,
            session: "none".into(),
            socket: None,
            machine: None,
        });
        match hub.workspace_placement(&run, &herdr).await {
            Placement::Refused(reason) => assert!(reason.contains("Herdr Core"), "{reason}"),
            _ => panic!("Herdr Core stays disabled with a named reason"),
        }
    }

    #[tokio::test]
    async fn placement_refuses_an_unreachable_herdr_with_its_reason() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let run = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let w = store.create_workstream(&p.id, "W").unwrap();
            store.create_run(&w.id, "claude", "/tmp", "none").unwrap()
        };
        match hub
            .workspace_placement(&run, &Herdr::Local(hub.herdr.clone()))
            .await
        {
            Placement::Refused(reason) => {
                assert!(reason.contains("Herdr unavailable"), "{reason}")
            }
            _ => panic!("an unusable Herdr must not fall back to another workspace"),
        }
    }

    /// Live proof against a real Herdr, never run by default. Set
    /// `DROVER_LIVE_HERDR_SESSION=drover-ff21-<unique>`: a NEW session name that
    /// this test starts, uses and deletes. Run with
    /// `cargo test --locked --lib live_herdr_workspace_proof -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "needs a real Herdr and an isolated session name"]
    async fn live_herdr_workspace_proof() {
        use std::process::{Command, Stdio};
        let session = std::env::var("DROVER_LIVE_HERDR_SESSION").expect("session name");
        assert!(
            session.starts_with("drover-ff21-") && session.len() > 14,
            "refusing a session name that could be the owner's"
        );
        let herdr = |args: &[&str]| {
            let out = Command::new("herdr")
                .args(["--session", &session])
                .args(args)
                .env_remove("HERDR_SESSION")
                .env_remove("HERDR_SOCKET_PATH")
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        // Reaps the server child on every path, including a failed assertion.
        struct Server(std::process::Child);
        impl Drop for Server {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let start_server = || {
            let child = Command::new("herdr")
                .args(["--session", &session, "server"])
                .env_remove("HERDR_SESSION")
                .env_remove("HERDR_SOCKET_PATH")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            for _ in 0..100 {
                if herdr(&["api", "snapshot"]).contains("session_snapshot") {
                    return Server(child);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            drop(Server(child));
            panic!("the named Herdr server did not start");
        };
        // Deletes the named session on every path, including a failed assertion.
        struct Teardown(String);
        impl Drop for Teardown {
            fn drop(&mut self) {
                for args in [
                    vec!["--session", &self.0, "server", "stop"],
                    vec!["session", "delete", &self.0],
                ] {
                    let _ = Command::new("herdr")
                        .args(args)
                        .env_remove("HERDR_SESSION")
                        .env_remove("HERDR_SOCKET_PATH")
                        .output();
                }
            }
        }
        let _teardown = Teardown(session.clone());
        let mut server = start_server();
        let dir = tempfile::tempdir().unwrap();
        let open_hub = || {
            let mut h = hub(dir.path());
            {
                let mut store = h.store.lock().unwrap();
                store.data.local_herdr_target = Some(crate::herdr::HerdrTarget::tui(&session));
                store.save().unwrap();
            }
            Arc::get_mut(&mut h).unwrap().herdr = HerdrClient::new("herdr", session.as_str());
            h
        };
        let marked = || -> Vec<(String, String)> {
            let snapshot: serde_json::Value =
                serde_json::from_str(&herdr(&["api", "snapshot"])).unwrap();
            snapshot["result"]["snapshot"]["workspaces"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|w| w["label"].as_str().unwrap_or("").contains("[drover:"))
                .map(|w| {
                    (
                        w["workspace_id"].as_str().unwrap().to_string(),
                        w["label"].as_str().unwrap().to_string(),
                    )
                })
                .collect()
        };
        let id_of = |placement: Placement| match placement {
            Placement::Workspace(id) => id,
            Placement::Ungrouped(r) => panic!("ungrouped: {r}"),
            Placement::Refused(r) => panic!("refused: {r}"),
        };
        let hub1 = open_hub();
        let run = {
            let mut store = hub1.store.lock().unwrap();
            let p = store.create_project("Live proof project").unwrap();
            let w = store.create_workstream(&p.id, "Live proof work").unwrap();
            store.create_run(&w.id, "claude", "/tmp", &session).unwrap()
        };
        let endpoint = Herdr::Local(hub1.herdr.clone());

        // 1. Concurrent creates: three launches, one workspace.
        let (a, b, c) = tokio::join!(
            hub1.workspace_placement(&run, &endpoint),
            hub1.workspace_placement(&run, &endpoint),
            hub1.workspace_placement(&run, &endpoint)
        );
        let (a, b, c) = (id_of(a), id_of(b), id_of(c));
        assert!(a == b && b == c, "{a} {b} {c}");
        let created = marked();
        assert_eq!(created.len(), 1, "{created:?}");
        println!(
            "LIVE create + concurrent: one workspace {a} labelled {:?}",
            created[0].1
        );

        // 2. Restart persistence: stop and restart the Herdr server and the hub.
        herdr(&["server", "stop"]);
        let _ = server.0.wait();
        server = start_server();
        let after_restart = marked();
        println!("LIVE Herdr restart: workspaces with a marker afterwards: {after_restart:?}");
        drop(endpoint);
        drop(hub1);
        let hub2 = open_hub();
        let endpoint = Herdr::Local(hub2.herdr.clone());
        assert_eq!(
            after_restart, created,
            "the label token survives a Herdr restart"
        );
        assert_eq!(id_of(hub2.workspace_placement(&run, &endpoint).await), a);
        assert_eq!(marked().len(), 1, "the reopened hub reused the binding");
        println!("LIVE hub reopened from its state file: reused {a}");

        // 3. A relabelled workspace is refused, never adopted.
        herdr(&["workspace", "rename", &a, "Not Drover's"]);
        match hub2.workspace_placement(&run, &endpoint).await {
            Placement::Refused(reason) => println!("LIVE relabelled workspace refused: {reason}"),
            _ => panic!("a relabelled workspace must be refused"),
        }
        herdr(&["workspace", "rename", &a, &created[0].1]);
        assert_eq!(id_of(hub2.workspace_placement(&run, &endpoint).await), a);

        // 4. ID reuse after close. Herdr restarts its IDs once no workspace is
        // left: close the bound workspace, restart, and an unrelated workspace
        // takes the bound ID. It is present with another marker, so it is refused.
        herdr(&["workspace", "close", &a]);
        herdr(&["server", "stop"]);
        let _ = server.0.wait();
        server = start_server();
        herdr(&[
            "workspace",
            "create",
            "--cwd",
            "/tmp",
            "--label",
            "Unrelated",
            "--no-focus",
        ]);
        let snapshot: serde_json::Value =
            serde_json::from_str(&herdr(&["api", "snapshot"])).unwrap();
        let unrelated = snapshot["result"]["snapshot"]["workspaces"][0]["workspace_id"]
            .as_str()
            .unwrap()
            .to_string();
        println!("LIVE closed {a}; after a Herdr restart an unrelated workspace is {unrelated} (ID reused: {})", unrelated == a);
        assert_eq!(unrelated, a, "Herdr reuses the ID");
        match hub2.workspace_placement(&run, &endpoint).await {
            Placement::Refused(reason) => println!("LIVE reused ID refused: {reason}"),
            _ => panic!("a reused ID must be refused, not adopted"),
        }
        assert_eq!(marked().len(), 0, "nothing was created or relabelled");
        herdr(&["workspace", "close", &unrelated]);
        let again = id_of(hub2.workspace_placement(&run, &endpoint).await);
        println!("LIVE after the unrelated workspace closed, recreated as {again}");
        let tokens: Vec<String> = hub2
            .store
            .lock()
            .unwrap()
            .data
            .herdr_workspaces
            .iter()
            .map(|b| b.token.clone())
            .collect();
        assert_eq!(tokens.len(), 1);
        assert!(
            !created[0].1.contains(&tokens[0]),
            "a new marker was minted"
        );
        assert!(hub2
            .store
            .lock()
            .unwrap()
            .ledger_events()
            .unwrap()
            .iter()
            .any(|e| e.kind == "workspace_recreated"));

        herdr(&["server", "stop"]);
        let _ = server.0.wait();
        let deleted = Command::new("herdr")
            .args(["session", "delete", &session])
            .env_remove("HERDR_SESSION")
            .env_remove("HERDR_SOCKET_PATH")
            .output()
            .unwrap();
        println!(
            "LIVE session delete: {}",
            String::from_utf8_lossy(&deleted.stdout)
        );
    }
}
