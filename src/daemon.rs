//! Hub daemon: owns `state.json` and the Herdr observer, and serves a
//! line-delimited JSON protocol on a Unix socket (mode 0600).

use crate::herdr::{is_trust_dialog, trust_keys, HerdrClient, HerdrError, Pane};
use crate::state::{
    InputOutcome, Priority, Project, Question, QuestionStatus, Run, RunStatus, Store, Workstream,
};
use crate::verify::{matching_instance, unchecked, verify, Verification};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Overview,
    CreateProject {
        name: String,
    },
    CreateWorkstream {
        project_id: String,
        name: String,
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
        workstream_id: String,
        cwd: String,
        #[serde(default = "default_cli")]
        cli: String,
    },
    Runs,
    DecideTrust {
        run_id: String,
        request_id: String,
        allow: bool,
    },
    /// Adopt an already running Claude Code pane into a workstream.
    AdoptPane {
        workstream_id: String,
        pane_id: String,
    },
    /// Focus a run's pane in Herdr, only while the pane is still verified.
    FocusRun {
        run_id: String,
    },
    /// Agent, via its run-scoped MCP server: report status.
    ReportStatus {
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
    Err {
        ok: bool,
        error: String,
    },
    Overview {
        ok: bool,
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
    Runs {
        ok: bool,
        runs: Vec<RunView>,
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
    Panes {
        ok: bool,
        herdr_session: String,
        panes: Option<Vec<Pane>>,
        error: Option<HerdrError>,
        outage: Option<crate::state::HostOutage>,
        affected_run_ids: Vec<String>,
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

struct Hub {
    store: Mutex<Store>,
    herdr: HerdrClient,
    mcp: McpSetup,
    /// Woken whenever an owner saves an answer.
    answered: tokio::sync::Notify,
    interactions: tokio::sync::Mutex<()>,
    host_observations: tokio::sync::Mutex<()>,
    active_waits: Mutex<HashMap<String, usize>>,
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

fn cli_label(cli: &str) -> &str {
    match cli {
        "claude" => "Claude Code",
        "codex" => "Codex",
        "opencode" => "OpenCode",
        other => other,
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

fn default_cli() -> String {
    "claude".into()
}

impl Hub {
    /// Validate, record the run as `launching`, and finish the launch in the
    /// background so the owner sees progress.
    fn launch(self: &Arc<Self>, workstream_id: &str, cwd: &str, cli: &str) -> Result<Run> {
        self.launch_configured(workstream_id, cwd, cli, None, None)
    }

    fn launch_configured(
        self: &Arc<Self>,
        workstream_id: &str,
        cwd: &str,
        cli: &str,
        settings: Option<crate::workflow::EffectiveLaunch>,
        confirmation: Option<(&str, &crate::workflow::LaunchOptions)>,
    ) -> Result<Run> {
        if !self.store.lock().unwrap().has_workstream(workstream_id) {
            anyhow::bail!("unknown workstream {workstream_id}");
        }
        if !matches!(cli, "claude" | "codex" | "opencode") {
            anyhow::bail!("unsupported agent CLI {cli}");
        }
        let cwd = cwd.trim();
        if !Path::new(cwd).is_absolute() {
            anyhow::bail!("working directory must be an absolute path");
        }
        if !Path::new(cwd).is_dir() {
            anyhow::bail!("working directory does not exist on this host: {cwd}");
        }
        let (run, created) = if let (Some((request_id, options)), Some(settings)) =
            (confirmation, settings.as_ref())
        {
            self.store.lock().unwrap().create_workflow_run(
                request_id,
                settings.clone(),
                &self.herdr.session,
                options,
            )?
        } else {
            (
                self.store.lock().unwrap().create_run_with_launch(
                    workstream_id,
                    cli,
                    cwd,
                    &self.herdr.session,
                    settings,
                )?,
                true,
            )
        };
        if !created {
            return Ok(run);
        }
        let hub = self.clone();
        let task_run = run.clone();
        tokio::spawn(async move {
            // A panic must not leave the run `launching` until the next restart.
            let id = task_run.id.clone();
            let h = hub.clone();
            if tokio::spawn(async move { h.finish_launch(task_run).await })
                .await
                .is_err()
            {
                hub.set(&id, |r| {
                    r.status = RunStatus::Unknown;
                    r.detail = "Launch outcome unknown: the launch task crashed".into();
                });
            }
        });
        Ok(run)
    }

    /// Adopt the live pane `pane_id`. Only a pane that Herdr reports as a
    /// Claude Code agent with a terminal ID can be tied to a run later.
    async fn adopt(&self, workstream_id: &str, pane_id: &str) -> Result<Run> {
        if !self.store.lock().unwrap().has_workstream(workstream_id) {
            anyhow::bail!("unknown workstream {workstream_id}");
        }
        let panes = self
            .herdr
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
        let tracked = store.data.runs.iter().find(|r| {
            r.status == RunStatus::Running
                && r.pane_id.as_deref() == Some(pane_id)
                && r.terminal_id == pane.terminal_id
                && (r.agent_session.is_none()
                    || pane.agent_session.is_none()
                    || r.agent_session == pane.agent_session)
        });
        if let Some(r) = tracked {
            anyhow::bail!("pane {pane_id} is already tracked as {}", r.id);
        }
        store.adopt_run(workstream_id, "claude", &self.herdr.session, pane)
    }

    async fn view(&self, mut run: Run, panes: &Result<Vec<Pane>, HerdrError>) -> RunView {
        let verification = match panes {
            Ok(p) => verify(&run, p, &self.herdr.session),
            Err(e) => unchecked(&format!("Herdr unavailable: {}", e.message)),
        };
        let native_blocked = panes.as_ref().ok().is_some_and(|p| {
            p.iter().any(|p| {
                Some(&p.pane_id) == run.pane_id.as_ref()
                    && p.agent_status.as_deref() == Some("blocked")
            })
        });
        let uncertain = run.launch_prompt_outcome == Some(InputOutcome::DeliveryUnknown)
            || run
                .trust_decision
                .as_ref()
                .is_some_and(|d| d.outcome == InputOutcome::DeliveryUnknown);
        let active = uncertain
            || run.awaiting_owner.is_some()
            || (native_blocked && verification.state == crate::verify::VerificationState::Verified);
        if (active && run.attention_since_ms.is_none())
            || (!active && panes.is_ok() && run.attention_since_ms.is_some())
        {
            let since = active.then(crate::state::now_ms);
            if let Ok(updated) = self
                .store
                .lock()
                .unwrap()
                .update_run(&run.id, |r| r.attention_since_ms = since)
            {
                run = updated;
            }
        }
        let trust_request_id = if run.cli == "claude"
            && run.awaiting_owner.as_deref() == Some("trust_folder")
            && run.trust_decision.is_none()
            && verification.controls.iter().any(|c| c == "focus")
        {
            self.herdr
                .read_agent(run.pane_id.as_deref().unwrap())
                .await
                .ok()
                .and_then(|screen| {
                    trust_keys(&screen, &run.cwd, true)?;
                    Some(trust_id(&run, &screen))
                })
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

    async fn run_views(&self) -> Vec<RunView> {
        let runs = self.store.lock().unwrap().data.runs.clone();
        let panes = self.herdr.panes().await;
        let mut views = Vec::new();
        for run in runs {
            views.push(self.view(run, &panes).await);
        }
        views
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
        let keys = trust_keys(&screen, &run.cwd, allow)
            .context("the native dialog is no longer addressable; open the pane")?;
        // Save intent before any key is sent, so cancellation/restart cannot repeat input.
        self.store
            .lock()
            .unwrap()
            .begin_trust_decision(run_id, request_id, allow)?;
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
        if run.adopted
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
    async fn wake_saved_answers(&self) {
        let _guard = self.interactions.lock().await;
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
        for q in pending {
            if self.active_waits.lock().unwrap().contains_key(&q.id) {
                continue;
            }
            let Ok(run) = self.recorded_run(&q.run_id) else {
                continue;
            };
            if run.agent_session.is_none() {
                continue;
            }
            let Ok(panes) = self.herdr.panes().await else {
                continue;
            };
            if verify(&run, &panes, &self.herdr.session)
                .controls
                .is_empty()
            {
                continue;
            }
            let Some(pane) = panes
                .iter()
                .find(|p| Some(&p.pane_id) == run.pane_id.as_ref())
            else {
                continue;
            };
            if !matches!(pane.agent_status.as_deref(), Some("idle" | "done")) {
                continue;
            }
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
            let prompt=format!("Drover saved the owner's answer to question {}. Call drover_get_answer with question_id \"{}\" to retrieve it; do not ask a new question.",q.id,q.id);
            let outcome = match self.herdr.prompt(&pane.pane_id, &prompt).await {
                Ok(()) => InputOutcome::Submitted,
                Err(_) => InputOutcome::DeliveryUnknown,
            };
            if let Err(e) = self.store.lock().unwrap().set_wake_outcome(&q.id, outcome) {
                eprintln!("could not save wake outcome: {e:#}");
            }
        }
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
            .herdr
            .panes()
            .await
            .map_err(|e| anyhow::anyhow!("Herdr unavailable: {}", e.message))?;
        let verification = verify(&run, &panes, &self.herdr.session);
        if !verification.controls.iter().any(|c| c == "focus") {
            anyhow::bail!("refused: {} ({})", verification.reason, run.id);
        }
        let pane = run.pane_id.as_deref().unwrap_or_default();
        self.herdr
            .focus_pane(pane)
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

    async fn submit_workflow_prompt(&self, id: &str) {
        let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
        loop {
            let _guard = self.interactions.lock().await;
            let Ok(run) = self.recorded_run(id) else {
                return;
            };
            let Some(settings) = &run.launch else {
                return;
            };
            if run.status != RunStatus::Running || run.launch_prompt_outcome.is_some() {
                return;
            }
            if let Ok(panes) = self.herdr.panes().await {
                if !verify(&run, &panes, &self.herdr.session)
                    .controls
                    .is_empty()
                {
                    if let Some(pane) = panes
                        .iter()
                        .find(|p| Some(&p.pane_id) == run.pane_id.as_ref())
                    {
                        if matches!(pane.agent_status.as_deref(), Some("idle" | "done")) {
                            let intent = self
                                .store
                                .lock()
                                .unwrap()
                                .begin_launch_prompt(id, pane.agent_session.clone());
                            match intent {
                                Ok(true) => {
                                    let success = self
                                        .herdr
                                        .prompt(&pane.pane_id, &settings.final_prompt)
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
                self.set(id, |r| {
                    r.detail =
                        "Workflow prompt was not sent: a verified idle pane was unavailable".into()
                });
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn start_launch(&self, run: Run) {
        let fail = |detail: String| {
            self.set(&run.id, |r| {
                r.status = RunStatus::Failed;
                r.detail = detail;
            })
        };
        let workspace = match self.herdr.panes().await {
            Ok(p) => p.into_iter().find_map(|p| p.workspace_id),
            Err(e) => return fail(format!("Herdr unavailable: {}", e.message)),
        };
        let Some(workspace) = workspace else {
            return fail("the Herdr session has no workspace to launch into".into());
        };
        let (mut agent_args, mut env) = match crate::mcp::launch_setup(
            &self.mcp.dir,
            &self.mcp.exe,
            &self.mcp.socket,
            &run.id,
            &run.cli,
        ) {
            Ok(setup) => setup,
            Err(e) => return fail(format!("could not prepare MCP configuration: {e:#}")),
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
        let label = format!("{} {}", run.cli, run.id);
        let tab = match self
            .herdr
            .create_tab(&workspace, &run.cwd, &label, &env)
            .await
        {
            Ok(t) => t,
            // Creating the tab is the only step before the agent starts, so
            // a failure of it is a confirmed non-launch.
            Err(e) if e.kind == "timeout" => {
                // The tab may exist. Look it up by label so the owner can find it.
                let found = self.herdr.find_tab_pane(&label).await.ok().flatten();
                return self.set(&run.id, |r| {
                    r.status = RunStatus::Unknown;
                    r.detail = format!("Launch outcome unknown: {}", e.message);
                    if let Some(t) = found {
                        r.pane_id = Some(t.pane_id);
                        r.terminal_id = t.terminal_id;
                    }
                });
            }
            Err(e) => return fail(e.message),
        };
        self.set(&run.id, |r| {
            r.pane_id = Some(tab.pane_id.clone());
            r.terminal_id = tab.terminal_id.clone();
            r.detail = format!("Starting {}", cli_label(&run.cli));
        });
        match self
            .herdr
            .start_agent(&run.id, &run.cli, &tab.pane_id, &agent_args, READY_TIMEOUT)
            .await
        {
            Ok(()) => {
                let identity = self
                    .herdr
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
                // A CLI dialog the owner must answer in the pane is not a failure.
                let screen = self.herdr.read_agent(&tab.pane_id).await;
                if run.cli == "claude" && screen.is_ok_and(|s| is_trust_dialog(&s)) {
                    return self.await_trust(&run, &tab.pane_id).await;
                }
                // An unsupported native prompt still belongs to a live CLI, but
                // only the pane may answer it in this terminal launch mode.
                let blocked = self.herdr.panes().await.ok().and_then(|panes| {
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
    async fn await_trust(&self, run: &Run, pane: &str) {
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
            match self.herdr.read_agent(pane).await {
                Ok(s) if is_trust_dialog(&s) => {}
                // The dialog is gone: the owner answered. Claude Code may still be
                // starting, so wait until Herdr reports it. A refusal exits the
                // CLI, which the read error below catches.
                Ok(_) => {
                    let recorded = self.recorded_run(&run.id).ok();
                    let live = self.herdr.panes().await.ok().and_then(|panes| {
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
                    let left = matches!(self.herdr.panes().await, Ok(p)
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
            Request::Overview => {
                let s = self.store.lock().unwrap();
                Response::Overview {
                    ok: true,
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
            } => match crate::workflow::resolve(
                &self.store.lock().unwrap().data,
                &workstream_id,
                &options,
            ) {
                Ok(preview) => Response::Preview { ok: true, preview },
                Err(e) => err(e),
            },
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
                let settings = crate::workflow::resolve(
                    &self.store.lock().unwrap().data,
                    &workstream_id,
                    &options,
                );
                match settings {
                    Ok(settings) if settings == *expected => {
                        let cwd = settings.cwd.clone();
                        let cli = settings.cli.clone();
                        match self.launch_configured(
                            &workstream_id,
                            &cwd,
                            &cli,
                            Some(settings),
                            Some((&request_id, &options)),
                        ) {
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
            Request::DecideTrust {
                run_id,
                request_id,
                allow,
            } => match self.decide_trust(&run_id, &request_id, allow).await {
                Ok(run) => Response::RunView { ok: true, run },
                Err(e) => err(e),
            },
            Request::LaunchRun {
                workstream_id,
                cwd,
                cli,
            } => match self.launch(&workstream_id, &cwd, &cli) {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::Runs => Response::Runs {
                ok: true,
                runs: self.run_views().await,
            },
            Request::AdoptPane {
                workstream_id,
                pane_id,
            } => match self.adopt(&workstream_id, &pane_id).await {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::FocusRun { run_id } => match self.focus(&run_id).await {
                Ok(v) => Response::RunView { ok: true, run: v },
                Err(e) => err(e),
            },
            Request::ReportStatus { run_id, message } => {
                self.capture_reporting_session(&run_id).await;
                match self.store.lock().unwrap().report_status(&run_id, &message) {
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
                let _observation = self.host_observations.lock().await;
                let (panes, error) = match self.herdr.panes().await {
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
                        .filter(|r| {
                            r.herdr_session == self.herdr.session && r.status != RunStatus::Failed
                        })
                        .map(|r| r.id.clone())
                        .collect()
                } else {
                    vec![]
                };
                Response::Panes {
                    ok: true,
                    herdr_session: self.herdr.session.clone(),
                    panes,
                    error,
                    outage,
                    affected_run_ids,
                }
            }
        }
    }
}

/// Longest accepted request line, in bytes, including the newline.
const MAX_LINE: u64 = 1 << 20;

async fn reply(w: &mut tokio::net::unix::OwnedWriteHalf, resp: &Response) -> Result<()> {
    let mut out = serde_json::to_vec(resp)?;
    out.push(b'\n');
    w.write_all(&out).await?;
    Ok(())
}

/// Resolves when the peer closes its end. Pipelined bytes are not a hang-up.
async fn hung_up(r: &mut BufReader<tokio::net::unix::OwnedReadHalf>) {
    loop {
        match r.fill_buf().await {
            Ok([]) | Err(_) => return,
            Ok(_) => std::future::pending::<()>().await,
        }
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
            let resp = Response::Err {
                ok: false,
                error: format!("request line exceeds {MAX_LINE} bytes"),
            };
            reply(&mut w, &resp).await?;
            return Ok(());
        }
        let resp = match serde_json::from_slice::<Request>(&buf) {
            // A client that hangs up mid-request (a cancelled agent call) must
            // not leave its handler waiting, or consume an answer unseen.
            Ok(req) => tokio::select! {
                resp = hub.handle(req) => resp,
                () = hung_up(&mut r) => return Ok(()),
            },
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
    listener: UnixListener,
    store: Store,
    herdr: HerdrClient,
    mcp: McpSetup,
) -> Result<()> {
    let hub = Arc::new(Hub {
        store: Mutex::new(store),
        herdr,
        mcp,
        answered: tokio::sync::Notify::new(),
        interactions: tokio::sync::Mutex::new(()),
        host_observations: tokio::sync::Mutex::new(()),
        active_waits: Mutex::new(HashMap::new()),
    });
    let waking = hub.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            waking.wake_saved_answers().await;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn hub(dir: &Path) -> Arc<Hub> {
        Arc::new(Hub {
            store: Mutex::new(Store::open(dir.join("state.json")).unwrap()),
            herdr: HerdrClient::new("herdr-unused", "none"),
            mcp: McpSetup {
                exe: "drover".into(),
                socket: dir.join("hub.sock"),
                dir: dir.join("mcp"),
            },
            answered: tokio::sync::Notify::new(),
            interactions: tokio::sync::Mutex::new(()),
            host_observations: tokio::sync::Mutex::new(()),
            active_waits: Mutex::new(HashMap::new()),
        })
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
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!conn.is_finished());
        drop(w);
        tokio::time::timeout(Duration::from_secs(2), conn)
            .await
            .expect("handler kept waiting after the client hung up")
            .unwrap()
            .unwrap();
    }
}
