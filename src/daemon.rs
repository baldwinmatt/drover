//! Hub daemon: owns `state.json` and the Herdr observer, and serves a
//! line-delimited JSON protocol on a Unix socket (mode 0600).

use crate::herdr::NewTab;
use crate::herdr::{is_trust_dialog, trust_keys, HerdrClient, HerdrError, Pane};
use crate::host::{Herdr, HostState, Link, RemoteConfig};
use crate::spoke::{tab_from, Outcome};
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

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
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
        agent_kind: crate::state::AgentKind,
        workstream_id: String,
        cwd: String,
        #[serde(default = "default_cli")]
        cli: String,
        #[serde(default)]
        host: Option<String>,
    },
    ArchiveRun {
        run_id: String,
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
    DecideTrust {
        run_id: String,
        request_id: String,
        allow: bool,
    },
    /// Adopt an already running Claude Code pane into a workstream.
    AdoptPane {
        #[serde(default)]
        agent_kind: crate::state::AgentKind,
        workstream_id: String,
        pane_id: String,
    },
    /// Focus a run's pane in Herdr, only while the pane is still verified.
    FocusRun {
        run_id: String,
    },
    /// Agent, via its run-scoped MCP server: report status.
    ReportStatus {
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
    /// Owner: every host and its state.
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
    #[serde(flatten)]
    pub run: Run,
    pub verification: Verification,
    /// Only present while the fresh pane and exact native dialog are verified.
    pub trust_request_id: Option<String>,
    pub native_blocked: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Response {
    Planning {
        ok: bool,
        planning: crate::planning::PlanningData,
    },
    Map {
        ok: bool,
        map: crate::planning::TrackedMap,
    },
    MapDecision {
        ok: bool,
        map: Option<crate::planning::TrackedMap>,
        outcome: crate::planning::DecisionOutcome,
    },
    SourcePreview {
        ok: bool,
        source_preview: crate::planning::SourcePreview,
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
    Done {
        ok: bool,
    },
    LedgerDeleted {
        ok: bool,
        purge_pending: bool,
        message: Option<String>,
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
    Questions {
        ok: bool,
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

struct Hub {
    store: Arc<Mutex<Store>>,
    herdr: HerdrClient,
    remotes: BTreeMap<String, Arc<Link>>,
    mcp: McpSetup,
    /// Woken whenever an owner saves an answer.
    answered: tokio::sync::Notify,
    interactions: tokio::sync::Mutex<()>,
    host_observations: Mutex<Weak<tokio::sync::OnceCell<PaneSnapshot>>>,
    host_snapshot: Mutex<Option<PaneSnapshot>>,
    github_observations: tokio::sync::Mutex<()>,
    github_session: Arc<Mutex<crate::github::Session>>,
    reconcile_retries: Mutex<HashMap<String, (tokio::time::Instant, Duration)>>,
    source_launches: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    source_observations: MapObservationLocks,
    local_map_reads: Arc<Mutex<HashSet<String>>>,
    active_waits: Mutex<HashMap<String, usize>>,
    resuming_prompts: Mutex<HashSet<String>>,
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

fn launch_tab_label(run: &Run) -> String {
    format!("{} {}", run.cli, run.id)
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

fn default_cli() -> String {
    "claude".into()
}

impl Hub {
    /// Report why a remote host cannot be used before its Herdr target is
    /// consulted: a host that has never completed a Hello has no target, and
    /// the owner needs the connectivity reason, not "unverified".
    fn ensure_host_connected(&self, host: &str, refusal: &str) -> Result<()> {
        if let Some(link) = self.remotes.get(host) {
            if !link.is_connected() {
                anyhow::bail!("{refusal}: {}", link.status().detail);
            }
        }
        Ok(())
    }

    fn herdr_for(&self, host: &str) -> Result<Herdr> {
        let endpoint = if host == LOCAL_HOST {
            Herdr::Local(self.herdr.clone())
        } else {
            Herdr::Remote(
                self.remotes
                    .get(host)
                    .with_context(|| format!("unknown host {host}"))?
                    .clone(),
            )
        };
        let store = self.store.lock().unwrap();
        let configured = if host == LOCAL_HOST {
            store.data.local_herdr_target.as_ref()
        } else {
            store
                .data
                .hosts
                .iter()
                .find(|h| h.id == host)
                .and_then(|h| h.herdr_target.as_ref())
        };
        let target = configured.context("Herdr target is unverified; no fallback was attempted")?;
        target.ensure_supported()?;
        anyhow::ensure!(
            endpoint.target().as_ref() == Some(target),
            "Herdr target changed or is unverified; no fallback was attempted"
        );
        Ok(endpoint)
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
                            .map(|watch| (watch.identity(), Some(format!("{error:#}"))))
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
                            .map(|watch| (watch.identity(), Some(message.into())))
                            .collect(),
                    })?;
                anyhow::bail!(message);
            }
        };
        self.store.lock().unwrap().apply_github(sync)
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
        if !matches!(cli, "claude" | "codex" | "opencode") {
            anyhow::bail!("unsupported agent CLI {cli}");
        }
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
        let endpoint = self.endpoint_for_run(&run);
        let verification = match &endpoint {
            Err(error) => Verification {
                state: crate::verify::VerificationState::Unverified,
                reason: format!("Execution target uncertain: {error:#}"),
                controls: Vec::new(),
            },
            Ok(endpoint) => match panes {
                Ok(p) => verify(&run, p, &endpoint.session()),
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
        let uncertain = !run.unacknowledged_input_ids().is_empty();
        let active = uncertain
            || (run.status == RunStatus::Launching
                && run.awaiting_owner.is_some()
                && verification.state == crate::verify::VerificationState::Verified)
            || native_blocked;
        if (active && run.attention_since_ms.is_none())
            || (!active && panes.is_ok() && run.attention_since_ms.is_some())
        {
            let since = active.then(crate::state::now_ms);
            let saved = self
                .store
                .lock()
                .unwrap()
                .update_run(&run.id, |r| r.attention_since_ms = since);
            match saved {
                Ok(updated) => run = updated,
                Err(error) => {
                    // Store::update_run keeps the in-memory change when the write
                    // fails, so the flag stands and the next successful save of
                    // any kind persists it; later observations do not re-save.
                    // Report the state just observed.
                    eprintln!("could not save attention state for {}: {error:#}", run.id);
                    run.attention_since_ms = since;
                }
            }
        }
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
        RunView {
            run,
            verification,
            trust_request_id,
            native_blocked,
        }
    }

    fn record_attention_observation(&self, host: &str, panes: &Result<Vec<Pane>, HerdrError>) {
        let Ok(endpoint) = self.herdr_for(host) else {
            return;
        };
        let session = endpoint.session();
        let pin = match endpoint {
            Herdr::Local(_) => None,
            Herdr::Remote(link) => Some(link.pinned()),
        };
        let mut store = self.store.lock().unwrap();
        let changes: Vec<_> = store
            .data
            .runs
            .iter()
            .filter(|run| run.host == host)
            .filter_map(|run| {
                let endpoint_valid = pin
                    .as_ref()
                    .is_none_or(|pin| run.spoke_id.is_some() && &run.spoke_id == pin);
                let native = endpoint_valid
                    && panes.as_ref().is_ok_and(|live| {
                        verify(run, live, &session).state
                            == crate::verify::VerificationState::Verified
                            && live.iter().any(|p| {
                                Some(&p.pane_id) == run.pane_id.as_ref()
                                    && p.agent_status.as_deref() == Some("blocked")
                            })
                    });
                let uncertain = !run.unacknowledged_input_ids().is_empty();
                let waiting = run.status == RunStatus::Launching
                    && run.awaiting_owner.is_some()
                    && endpoint_valid
                    && panes.as_ref().is_ok_and(|live| {
                        verify(run, live, &session).state
                            == crate::verify::VerificationState::Verified
                    });
                let active = uncertain || waiting || native;
                ((active && run.attention_since_ms.is_none())
                    || (!active && panes.is_ok() && run.attention_since_ms.is_some()))
                .then(|| (run.id.clone(), active.then(crate::state::now_ms)))
            })
            .collect();
        for (id, since) in changes {
            if let Err(error) = store.update_run(&id, |run| run.attention_since_ms = since) {
                eprintln!("could not save observed native attention: {error:#}");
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

    /// Saved answers wake only a verified idle instance of the recorded session.
    /// Marking before input gives at-most-once submission even after a restart.
    fn wake_eligible(&self, run: &Run) -> bool {
        run.archived_ms.is_none()
            && run.host == LOCAL_HOST
            && self.endpoint_for_run(run).is_ok()
            && run.status == RunStatus::Running
            && run.herdr_session == self.herdr.session
            && run.agent_session.is_some()
            && run.pane_id.is_some()
            && run.terminal_id.is_some()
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
                if store
                    .set_wake_outcome(&q.id, InputOutcome::Sending)
                    .is_err()
                {
                    continue;
                }
            }
            woken.insert(run.id.clone());
            let prompt=format!("Drover saved the owner's answer to question {}. Call drover_get_answer with question_id \"{}\" to retrieve it; do not ask a new question.",q.id,q.id);
            let outcome = match self.herdr.prompt(&pane.pane_id, &prompt).await {
                Ok(()) => InputOutcome::Submitted,
                Err(_) => InputOutcome::DeliveryUnknown,
            };
            if let Err(error) = self.store.lock().unwrap().set_wake_outcome(&q.id, outcome) {
                eprintln!("could not save wake outcome: {error:#}");
            }
            snapshot = None;
        }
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
        for (id, l) in &self.remotes {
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

    /// Only a fresh, verified absence permits archiving. Never sends pane input.
    async fn check_terminal_absent(&self, run: &Run) -> Result<()> {
        anyhow::ensure!(
            run.terminal_id.is_some(),
            "no terminal was recorded for this run"
        );
        let endpoint = self.endpoint_for_run(run)?;
        let panes = self
            .host_panes(&run.host)
            .await
            .map_err(|e| anyhow::anyhow!("host state unknown: {}", e.message))?;
        match matching_instance(run, &panes, &endpoint.session()) {
            Ok(_) => anyhow::bail!("live pane. Open the pane to finish or exit it"),
            Err(v) if v.state == crate::verify::VerificationState::Gone => Ok(()),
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
        self.check_terminal_absent(&run)
            .await
            .map_err(|error| anyhow::anyhow!("Archive refused: {error:#}"))?;
        let _guard = self.interactions.lock().await;
        // A host rebind during the read cannot establish absence for the old spoke.
        self.endpoint_for_run(&run)?;
        // Re-read under the state lock after the asynchronous host check. Questions
        // arriving during that check must still block the archive.
        let mut store = self.store.lock().unwrap();
        Self::recheck_run_identity(&store, &run)?;
        store.set_run_archived(id, true, anyway)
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
        self.check_terminal_absent(&run)
            .await
            .map_err(|error| anyhow::anyhow!("Dismiss refused: {error:#}"))?;
        let _guard = self.interactions.lock().await;
        self.endpoint_for_run(&run)?;
        let question = {
            let mut store = self.store.lock().unwrap();
            Self::recheck_run_identity(&store, &run)?;
            store.dismiss_question(id)?
        };
        self.answered.notify_waiters();
        Ok(question)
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
            .host_panes(&run.host)
            .await
            .map_err(|e| anyhow::anyhow!("Herdr unavailable: {}", e.message))?;
        let verification = verify(&run, &panes, &self.endpoint_for_run(&run)?.session());
        if !verification.controls.iter().any(|c| c == "focus") {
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
        if run.archived_ms.is_some()
            || run.status != RunStatus::Running
            || run.launch.is_none()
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
            if run.archived_ms.is_some()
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
                r.no_herdr_launch_attempt = no_herdr_launch_attempt;
            })
        };
        let herdr = match self.endpoint_for_run(&run) {
            Ok(h) => h,
            Err(e) => return fail(format!("{e:#}"), true),
        };
        let remote = matches!(herdr, Herdr::Remote(_));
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
            match crate::mcp::launch_setup(
                &self.mcp.dir,
                &self.mcp.exe,
                &self.mcp.socket,
                &run.id,
                &run.cli,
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
        let label = launch_tab_label(&run);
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
            r.detail = format!("Starting {}", cli_label(&run.cli));
        });
        match herdr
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
        {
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
                self.set(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.detail = format!("{} is ready", cli_label(&run.cli));
                    if !r.pin_session(identity) {
                        r.status = RunStatus::Unknown;
                        r.detail = "Agent conversation changed during launch".into();
                    }
                });
            }
            Err(e) => {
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

    async fn handle(self: &Arc<Self>, req: Request) -> Response {
        let err = |e: anyhow::Error| Response::Err {
            ok: false,
            error: e.to_string(),
        };
        match req {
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
            Request::PreviewSource { request, options } => {
                match self.source_preview(&request, &options).await {
                    Ok(source_preview) => Response::SourcePreview {
                        ok: true,
                        source_preview,
                    },
                    Err(e) => err(e),
                }
            }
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
            } => match self.store.lock().unwrap().watch_repository(
                &project_id,
                &repository,
                &owner_login,
                enabled,
            ) {
                Ok(()) => Response::Done { ok: true },
                Err(e) => err(e),
            },
            Request::RefreshGitHub => match self.refresh_github().await {
                Ok(()) => self.artifact_response(),
                Err(e) => err(e),
            },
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
                    Ok(message) => Response::LedgerDeleted {
                        ok: true,
                        purge_pending: message.is_some(),
                        message,
                    },
                    Err(e) => err(e),
                }
            }
            Request::Overview => {
                let s = self.store.lock().unwrap();
                Response::Overview {
                    ok: true,
                    ledger_error: s.data.ledger_error.clone(),
                    herdr_session: self.herdr.session.clone(),
                    projects: s.data.projects.clone(),
                    workstreams: s.data.workstreams.clone(),
                    workflows: s.data.workflows.clone(),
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
            } => {
                let host = host.as_deref().unwrap_or(LOCAL_HOST);
                if host != LOCAL_HOST {
                    if let Err(e) = self.ensure_host_connected(
                        host,
                        &format!("host {host} is not connected, so nothing was launched"),
                    ) {
                        return err(e);
                    }
                    // Probe exactly the directory that will be launched.
                    if !Path::new(&cwd).is_absolute() {
                        return err(anyhow::anyhow!(
                            "working directory must be an absolute path"
                        ));
                    }
                    let endpoint = match self.herdr_for(host) {
                        Ok(endpoint) => endpoint,
                        Err(e) => return err(e),
                    };
                    match endpoint.directory_exists(&cwd).await {
                        Ok(true) => {}
                        Ok(false) => {
                            return err(anyhow::anyhow!(
                                "working directory does not exist on host {host}: {cwd}"
                            ))
                        }
                        Err(e) => return err(anyhow::anyhow!(e.message)),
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
                        None,
                        None,
                    )
                    .await
                {
                    Ok(run) => Response::Run { ok: true, run },
                    Err(e) => err(e),
                }
            }
            Request::Hosts => Response::Hosts {
                ok: true,
                hosts: self.host_views(),
            },
            Request::DismissHost { host_id, outage } => match self.remotes.get(&host_id) {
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
            },
            Request::RebindHost { host_id, spoke_id } => match self.remotes.get(&host_id) {
                Some(l) => match l.rebind(&spoke_id).await {
                    Ok(()) => Response::Hosts {
                        ok: true,
                        hosts: self.host_views(),
                    },
                    Err(e) => err(e),
                },
                None => err(anyhow::anyhow!("unknown host {host_id}")),
            },
            Request::ArchiveRun { run_id, anyway } => match self.archive_run(&run_id, anyway).await
            {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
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
                                    || r.attention_since_ms.is_some()
                                    || r.awaiting_owner.is_some()
                                    || !r.unacknowledged_input_ids().is_empty()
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
                    Response::RunView {
                        ok: true,
                        run: self.view(run, &panes).await,
                    }
                }
                Err(e) => err(e),
            },
            Request::AdoptPane {
                agent_kind,
                workstream_id,
                pane_id,
            } => match self.adopt(&workstream_id, &pane_id, agent_kind).await {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::FocusRun { run_id } => match self.focus(&run_id).await {
                Ok(v) => Response::RunView { ok: true, run: v },
                Err(e) => err(e),
            },
            Request::ReportStatus {
                run_id,
                message,
                completed,
            } => {
                self.capture_reporting_session(&run_id).await;
                match self
                    .store
                    .lock()
                    .unwrap()
                    .report_completion(&run_id, &message, completed)
                {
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
                let mut questions = self.store.lock().unwrap().data.questions.clone();
                questions.reverse();
                Response::Questions {
                    ok: true,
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
            tokio::time::sleep(HOST_POLL).await;
        }
    });
    for (id, link) in &hub.remotes {
        let (id, link, hub) = (id.clone(), link.clone(), hub.clone());
        tasks.spawn(async move {
            loop {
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
    while let Some(result) = tasks.join_next().await {
        if let Err(error) = result {
            std::panic::resume_unwind(error.into_panic());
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
                    if store.data.runs.iter().any(|run| {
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
            let label = launch_tab_label(&run);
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

/// Serve on an already-bound listener until the task is dropped.
pub async fn run(
    listener: BoundSocket,
    store: Store,
    herdr: HerdrClient,
    mcp: McpSetup,
    remotes: Vec<RemoteConfig>,
) -> Result<()> {
    let mut store = store;
    // Persist the explicitly configured local selector, never rewriting run pins.
    if store
        .data
        .local_herdr_target
        .as_ref()
        .is_none_or(|t| t.backend == crate::herdr::HerdrBackend::Tui)
    {
        store.data.local_herdr_target = Some(herdr.target());
        store.save()?;
    }
    let store = Arc::new(Mutex::new(store));
    let mut links = BTreeMap::new();
    for cfg in remotes {
        let id = cfg.id.clone();
        let (pinned, saved_status) = {
            let mut s = store.lock().unwrap();
            s.upsert_host(&id, &cfg.target)?;
            let h = s.data.hosts.iter().find(|h| h.id == id).unwrap();
            (h.spoke_id.clone(), h.link_status.clone())
        };
        let st = store.clone();
        let hid = id.clone();
        let save_pin: crate::host::PinSaver =
            Box::new(move |pin| st.lock().unwrap().set_host_pin(&hid, pin));
        let st = store.clone();
        let hid = id.clone();
        let save_status: crate::host::StatusSaver =
            Box::new(move |status| st.lock().unwrap().set_host_status(&hid, status));
        links.insert(
            id,
            Link::new(cfg, pinned, saved_status, save_pin, save_status),
        );
    }
    let hub = Arc::new(Hub {
        store,
        herdr,
        remotes: links,
        mcp,
        answered: tokio::sync::Notify::new(),
        interactions: tokio::sync::Mutex::new(()),
        host_observations: Mutex::new(Weak::new()),
        host_snapshot: Mutex::new(None),
        github_observations: tokio::sync::Mutex::new(()),
        github_session: Default::default(),
        reconcile_retries: Default::default(),
        source_launches: Default::default(),
        source_observations: Mutex::new(HashMap::new()),
        local_map_reads: Arc::default(),
        active_waits: Mutex::new(HashMap::new()),
        resuming_prompts: Mutex::new(HashSet::new()),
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

/// Prepare and lock a daemon state directory for its full lifetime.
pub fn lock_state_directory(dir: &Path, name: &str, role: &str) -> Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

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
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("opening {role} state lock {}", path.display()))?;
    // SAFETY: the descriptor remains owned by the returned file.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
            anyhow::bail!("a {role} is already using {}", dir.display());
        }
        return Err(error).with_context(|| {
            format!(
                "locking {role} state directory {}: the state directory needs a filesystem with flock support (NFSv3 without a lock manager and some FUSE mounts lack it); use a local --state-dir (for a spoke, also pass --spoke-socket to the hub)",
                dir.display()
            )
        });
    }
    Ok(file)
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
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    let socket = canonical_socket_path(socket)?;
    let mut name = std::ffi::OsString::from(".drover-");
    name.push(socket.file_name().context("socket path needs a filename")?);
    name.push(".lock");
    let lease_path = socket.with_file_name(name);
    let mut lease = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lease_path)
        .with_context(|| format!("opening socket lock {}", lease_path.display()))?;
    // SAFETY: the lease descriptor stays owned by the bound listener.
    if unsafe { libc::flock(lease.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
            anyhow::bail!("a {role} is already listening on {}", socket.display());
        }
        return Err(error).with_context(|| {
            format!(
                "locking socket {}: the socket directory needs a filesystem with flock support; use a local --state-dir or --socket (for a spoke, also pass --spoke-socket to the hub)",
                socket.display()
            )
        });
    }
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
        Response::Artifacts {
            ok: true,
            artifact_data,
            map_associations,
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
                !data.planning.maps.iter().any(|m| m.id != id
                    && crate::planning::same_source_host(&m.source, &source)
                    && ((m.source.checkout == source.checkout && m.source.path == path)
                        || (accepts_location
                            && observed
                                .as_ref()
                                .ok()
                                .is_some_and(
                                    |next| m.location_binding.as_ref() == Some(&next.location)
                                )))),
                "authoritative map source is already registered"
            );
            if let Some(m) = data.planning.maps.iter_mut().find(|m| m.id == id) {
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
                    retired_numbers: Default::default(),
                    retired_tickets: Default::default(),
                    location_binding: observed.as_ref().ok().map(|s| s.location.clone()),
                    registration_revision: 1,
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
                for map in &store.data.planning.maps {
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
    fn require_map(&self, id: &str) -> Result<()> {
        crate::planning::valid_id(id)?;
        anyhow::ensure!(
            self.store
                .lock()
                .unwrap()
                .data
                .planning
                .maps
                .iter()
                .any(|m| m.id == id),
            "unknown map"
        );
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
            let map = s
                .data
                .planning
                .maps
                .iter()
                .find(|m| m.id == id)
                .context("unknown map")?
                .clone();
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
    async fn resolve_map_decision(
        &self,
        id: &str,
        ticket: u32,
        authority: crate::planning::DecisionAuthority,
        revision: String,
        request_id: String,
        answer: String,
    ) -> Result<crate::planning::TrackedMap> {
        self.require_map(id)?;
        let observation = self.observation_lock(id);
        let _observation = observation.lock().await;
        {
            let store = self.store.lock().unwrap();
            authority.validate(
                store
                    .data
                    .planning
                    .maps
                    .iter()
                    .find(|m| m.id == id)
                    .context("unknown map")?,
            )?;
        }
        let map = self.refresh_map_locked(id).await?;
        authority.validate(&map)?;
        anyhow::ensure!(map.unavailable.is_none(), "map source is unavailable");
        // Authority was checked against the frozen host/spoke/canonical source.
        // Use that source with the current verified transport selector; a session
        // selector is not a filesystem identity or a decision destination.
        let mut canonical_source = map.source.clone();
        canonical_source.checkout = authority.checkout.clone();
        canonical_source.path = Path::new(&authority.location)
            .strip_prefix(&authority.checkout)?
            .to_str()
            .context("source path is not UTF-8")?
            .into();
        let result = self
            .source_call(
                &canonical_source,
                crate::planning::SourceOperation::Resolve {
                    location: authority.location.clone(),
                    checkout: canonical_source.checkout.clone(),
                    path: canonical_source.path.clone(),
                    ticket,
                    revision,
                    request_id,
                    answer,
                },
            )
            .await
            .map_err(|e| {
                if e.kind == "decision_refused" {
                    anyhow::Error::new(crate::planning::DecisionRefused(e.message))
                } else {
                    anyhow::anyhow!(e.message)
                }
            })?;
        self.store.lock().unwrap().observe_map(
            id,
            &map.source,
            result.snapshot.context("source returned no map"),
        )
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
    async fn launch_source(
        self: &Arc<Self>,
        request_id: &str,
        expected: &crate::planning::SourcePreview,
    ) -> Result<Run> {
        crate::planning::valid_id(request_id)?;
        // Serialize revalidation and claim only against this execution host.
        // Recovery uses the same host gate; other hosts remain independent.
        // Only the host must be known here: an accepted request ID replays its
        // recorded run even if the host's Herdr target is unverified now. The
        // strict target check guards the new-launch path below.
        anyhow::ensure!(
            expected.settings.host == LOCAL_HOST
                || self.remotes.contains_key(&expected.settings.host),
            "unknown host {}",
            expected.settings.host
        );
        let launch = self.source_launch_lock(&expected.settings.host);
        let _launch = launch.lock().await;
        if let Some(run) = self
            .store
            .lock()
            .unwrap()
            .source_request(request_id)
            .cloned()
        {
            anyhow::ensure!(
                run.source_preview.as_ref() == Some(expected),
                "request ID belongs to another launch"
            );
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
                        r.no_herdr_launch_attempt = r.proven_never_started();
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
        drop(bind(&socket).expect("our own stale socket must be replaced after a metadata change"));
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
            super::bind_with(&socket, "hub daemon", &recorded, |_| Ok(()), || {})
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
        drop(bind(&socket).expect("a legacy four-field lease must still be recognised"));
        // And a modern lease survives whatever the device number does.
        drop(bind(&socket).expect("a three-field lease is recognised"));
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
            store: Arc::new(Mutex::new(store)),
            herdr: HerdrClient::new("herdr-unused", "none"),
            remotes: BTreeMap::new(),
            mcp: McpSetup {
                exe: "drover".into(),
                socket: dir.join("hub.sock"),
                dir: dir.join("mcp"),
            },
            answered: tokio::sync::Notify::new(),
            interactions: tokio::sync::Mutex::new(()),
            host_observations: Mutex::new(Weak::new()),
            host_snapshot: Mutex::new(None),
            github_observations: tokio::sync::Mutex::new(()),
            github_session: Default::default(),
            reconcile_retries: Default::default(),
            source_launches: Default::default(),
            source_observations: Mutex::new(HashMap::new()),
            local_map_reads: Arc::default(),
            active_waits: Mutex::new(HashMap::new()),
            resuming_prompts: Mutex::new(HashSet::new()),
            history_reader: Arc::new(tokio::sync::Mutex::new(crate::history::Reader::default())),
        })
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
            Arc::get_mut(&mut hub).unwrap().remotes.insert(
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
            hub.reconcile_host("z-healthy", &hub.remotes["z-healthy"])
                .await;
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
            retired_numbers: retired,
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
        });
        ("m".into(), 1)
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
}
