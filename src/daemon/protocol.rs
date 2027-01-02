use crate::herdr::{HerdrError, Pane};
use crate::host::HostState;
use crate::state::{Priority, Project, Question, Run, Workstream};
use crate::verify::Verification;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
    /// Queue a message from `run_id` for the run `to_run`.
    SendMessage {
        run_id: String,
        to_run: String,
        request_id: String,
        text: String,
    },
    /// Ask to wake `run_id` when a run finishes or a deadline passes.
    Wait {
        run_id: String,
        target: crate::waits::WaitTarget,
        deadline_seconds: Option<u64>,
    },
    CancelWait {
        run_id: String,
        wait_id: String,
    },
    /// Check, claim or release a branch or pull request for one run.
    Work {
        run_id: String,
        repository: String,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        pull_request: Option<u64>,
        #[serde(default)]
        intent: crate::work::WorkIntent,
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
    CountWatchForNeedsYou {
        project_id: String,
        repository: String,
        counted: bool,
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
    Outcomes {
        since_ms: u64,
        until_ms: u64,
    },
    MapGates {
        map_id: String,
    },
    Overview,
    CreateProject {
        name: String,
        #[serde(default)]
        slug: Option<String>,
        #[serde(default)]
        setup: crate::state::ProjectSetup,
    },
    /// Whether `path` is a folder on that host.
    CheckDirectory {
        host_id: String,
        path: String,
    },
    /// Create a checkout folder on that host.
    CreateDirectory {
        host_id: String,
        path: String,
        #[serde(default)]
        git_init: bool,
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
        /// Keys of the warnings the owner confirmed (see `ArchiveWarning::key`).
        #[serde(default)]
        acknowledged: Vec<String>,
    },
    ObserveMcpClient {
        hello: crate::run_controls::ClientHello,
    },
    /// The run the standing MCP bridge of a local CLI may act for.
    ResolveStandingClient {
        hello: crate::mcp::StandingHello,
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
    /// Archive a run. Warnings are never refusals: without the keys of every
    /// warning in `acknowledged`, nothing changes and the list is returned.
    ArchiveRun {
        run_id: String,
        #[serde(default)]
        acknowledged: Vec<String>,
    },
    /// IDs of every unarchived run matching `search`, across all retained history.
    ArchivableRunsV1 {
        search: Option<String>,
    },
    /// What archiving each run would warn about. Changes nothing.
    PreviewArchiveRuns {
        run_ids: Vec<String>,
    },
    /// Archive each run whose warnings are still exactly the ones confirmed.
    ArchiveRuns {
        runs: Vec<crate::lifecycle::ConfirmedArchive>,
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
    /// Read what a run's pane shows, only while the pane is verified.
    ReadScreen {
        run_id: String,
    },
    /// Type into a run's verified pane: `text` verbatim, then `keys` by name.
    /// `identity` is the one the screen was read under, so input never follows
    /// the pane to another terminal or conversation.
    SendPaneInput {
        run_id: String,
        identity: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        keys: Vec<String>,
    },
    /// Agent, via its run-scoped MCP server: report status.
    ReportStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completion_outcome: Option<crate::state::CompletionOutcome>,
        #[serde(default)]
        completed: bool,
        run_id: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ticket_gate: Option<crate::state::TicketGate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parts: Option<Box<crate::state::StatusParts>>,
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
    /// Agent: withdraw a question or batch this run no longer needs answered.
    Withdraw {
        run_id: String,
        target: crate::state::WithdrawTarget,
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
    pub unverified_archive: Option<Box<crate::state::ArchiveOverrides>>,
    /// Request IDs of owner prompts with unknown, undismissed delivery. No bodies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owner_prompt_unknown: Vec<String>,
    /// What the run is waiting on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<crate::waits::Wait>,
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
    pub(super) fn as_str(self) -> &'static str {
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
    StandingClient {
        ok: bool,
        run_id: Option<String>,
    },
    ReconnectRequired {
        ok: bool,
        reconnect: bool,
        error: String,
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
    Screen {
        ok: bool,
        screen: String,
        identity: String,
    },
    OwnerPrompts {
        ok: bool,
        owner_prompts: Vec<crate::state::DeliveryView>,
        send: crate::run_controls::Capability,
        /// The run's own messages to other runs.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sent: Vec<crate::state::DeliveryView>,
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
    Wait {
        ok: bool,
        wait: crate::waits::WaitReceipt,
    },
    Message {
        ok: bool,
        message: crate::messages::MessageReceipt,
    },
    Work {
        ok: bool,
        work: super::work::WorkReport,
    },
    Artifacts {
        ok: bool,
        artifact_data: crate::artifacts::ArtifactData,
        #[serde(default)]
        work: Vec<crate::work::WorkItem>,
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
    /// Archive changed nothing: the owner must confirm these warnings first.
    ArchiveWarnings {
        ok: bool,
        error: String,
        warnings: Vec<crate::lifecycle::ArchiveWarning>,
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
    Outcomes {
        ok: bool,
        outcomes: crate::outcomes::Outcomes,
    },
    MapGates {
        ok: bool,
        gates: crate::ticket_gates::MapGates,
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
        unverified_archives: BTreeMap<String, crate::state::ArchiveOverrides>,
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
    ArchivableRunsV1 {
        ok: bool,
        run_ids: Vec<String>,
    },
    ArchivePreview {
        ok: bool,
        runs: Vec<crate::lifecycle::ArchivePreview>,
    },
    ArchiveResults {
        ok: bool,
        results: Vec<crate::lifecycle::ArchiveResult>,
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
    /// Answer to `CheckDirectory` and `CreateDirectory`.
    Directory {
        ok: bool,
        exists: bool,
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

/// How a launched agent reaches its run-scoped MCP server.
#[derive(Debug, Clone)]
pub struct McpSetup {
    /// The `drover` executable the agent CLI starts as its MCP server.
    pub exe: std::path::PathBuf,
    pub socket: std::path::PathBuf,
    /// Directory for per-run MCP config files.
    pub dir: std::path::PathBuf,
}
