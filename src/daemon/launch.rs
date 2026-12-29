use super::*;

#[cfg(test)]
mod tests;

/// The owner-selected values checked together before recording a launch.
pub(super) struct LaunchSelection<'a> {
    pub(super) cwd: &'a str,
    pub(super) cli: &'a str,
    pub(super) host: &'a str,
    pub(super) agent_kind: crate::state::AgentKind,
}

/// How long Herdr gets to report the started agent as ready.
const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Why a launch's task prompt is being withheld because of what the pane shows.
/// Held only while its task waits, and rendered into the run's view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScreenHold {
    NoInputLine,
    Reconnecting,
}

impl ScreenHold {
    /// What `screen` says about typing into `cli`; `None` when nothing is in
    /// the way. A screen that could not be read is not a ready one.
    fn of(cli: &str, screen: Option<&str>) -> Option<Self> {
        let shows_input_line = input_line_check(cli)?;
        let Some(screen) = screen.filter(|screen| shows_input_line(screen)) else {
            return Some(Self::NoInputLine);
        };
        reconnecting_check(cli)
            .is_some_and(|reconnecting| reconnecting(screen))
            .then_some(Self::Reconnecting)
    }

    /// The run's detail while the wait lasts.
    pub(super) fn waiting_detail(self, cli: &str) -> String {
        let cli = cli_label(cli);
        let seconds = READY_TIMEOUT.as_secs();
        match self {
            Self::NoInputLine => format!("{PROMPT_UNSENT} waiting at what may be a sign-in, first-run or startup screen. Open the pane to check; Drover sends the task if {cli}'s input line shows within {seconds} seconds."),
            Self::Reconnecting => format!("{PROMPT_UNSENT} {cli} is reconnecting to its server. Drover sends the task if it reconnects within {seconds} seconds."),
        }
    }

    /// Added to the first-prompt timeout when the screen is what withheld it.
    fn timeout_hint(self, cli: &str) -> String {
        let cli = cli_label(cli);
        match self {
            Self::NoInputLine => format!(" Drover did not see {cli}'s input line; open the pane to check for a sign-in, first-run or startup screen."),
            Self::Reconnecting => format!(" {cli} was still reconnecting to its server."),
        }
    }
}

// The wait is shown only while the task that would end it is alive.
struct ScreenHoldGuard<'a> {
    hub: &'a Hub,
    id: &'a str,
}
impl Drop for ScreenHoldGuard<'_> {
    fn drop(&mut self) {
        self.hub.screen_holds.lock().unwrap().remove(self.id);
    }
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

impl Hub {
    /// Validate, record the run as `launching`, and finish the launch in the
    /// background so the owner sees progress.
    pub(super) async fn launch_configured(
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

    pub(super) fn spawn_recorded(self: &Arc<Self>, run: Run) {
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
    pub(super) async fn adopt(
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
        self.adopt_observed_pane(workstream_id, pane, &panes, agent_kind)
    }

    /// The store half of `adopt`, for a pane Herdr reported as a Claude Code agent
    /// with a terminal ID. One lock across the duplicate check and the insert.
    pub(super) fn adopt_observed_pane(
        &self,
        workstream_id: &str,
        pane: &crate::herdr::Pane,
        panes: &[crate::herdr::Pane],
        agent_kind: crate::state::AgentKind,
    ) -> Result<Run> {
        // The owner cleared the conversation of a run on this pane and the poll has
        // not noticed yet: replace that run exactly as the poll would, so the new
        // run stays with the old run's workstream and kind, whatever was picked.
        // Endpoints are read before the store lock, as the poll does.
        let on_pane: Vec<(Run, String)> = {
            let runs: Vec<Run> = self
                .store
                .lock()
                .unwrap()
                .data
                .runs
                .iter()
                .filter(|r| r.pane_id.as_deref() == Some(pane.pane_id.as_str()))
                .cloned()
                .collect();
            runs.into_iter()
                .filter_map(|run| {
                    let session = self.endpoint_for_run(&run).ok()?.session();
                    Some((run, session))
                })
                .collect()
        };
        let mut store = self.store.lock().unwrap();
        for (current, session) in &on_pane {
            if let Some(replacement) =
                self.replace_cleared_conversation(&mut store, current, panes, session)
            {
                return Ok(replacement.new);
            }
        }
        if let Some(r) = store
            .data
            .runs
            .iter()
            .find(|r| tracks_local_pane(r, pane, &self.herdr.session))
        {
            anyhow::bail!("pane {} is already tracked as {}", pane.pane_id, r.id);
        }
        store.adopt_named_run(
            workstream_id,
            "claude",
            &self.herdr.session,
            pane,
            agent_kind,
        )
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
        let identity = |id| crate::host::RequestIdentity::for_run(run, id);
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
        if let Ok(list) = herdr
            .workspaces(&crate::host::RequestIdentity::for_run(run, request_id))
            .await
        {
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

    /// Some CLIs create a conversation only on their first turn. Pin it when
    /// that launched process first reports through its run-scoped MCP bridge.
    /// Once recorded, a later conversation can never replace it.
    pub(super) async fn capture_reporting_session(&self, run_id: &str) {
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

    async fn finish_launch(&self, run: Run) {
        let id = run.id.clone();
        self.start_launch(run).await;
        self.submit_workflow_prompt(&id).await;
    }

    /// Resume a never-attempted task once at startup or after a confirmed start.
    /// Recovery requires a recorded native conversation; it cannot discover one
    /// by sending the task. Fresh pane verification still occurs before intent.
    pub(super) fn resume_first_prompt(self: &Arc<Self>, id: &str) {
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
        let _hold_guard = ScreenHoldGuard { hub: self, id };
        loop {
            // What this pass's screen check found in the way of the task.
            let mut hold = None;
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
                        let idle = matches!(pane.agent_status.as_deref(), Some("idle" | "done"));
                        if idle && input_line_check(&run.cli).is_some() {
                            let screen = endpoint.read_agent(&pane.pane_id).await.ok();
                            hold = ScreenHold::of(&run.cli, screen.as_deref());
                            if let Some(hold) = hold {
                                self.screen_holds
                                    .lock()
                                    .unwrap()
                                    .insert(id.to_string(), hold);
                            }
                        }
                        if idle && hold.is_none() {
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
            // A pass that did not see a hold, say on a busy pane, ends the shown wait.
            if hold.is_none() {
                self.screen_holds.lock().unwrap().remove(id);
            }
            drop(_guard);
            if tokio::time::Instant::now() >= deadline {
                let mut detail = self.first_prompt_timeout_detail(&run);
                if let Some(hold) = hold {
                    detail.push_str(&hold.timeout_hint(&run.cli));
                }
                self.set(id, |r| {
                    if r.launch_prompt_outcome.is_none() {
                        r.detail = detail;
                    }
                });
                return;
            }
            // A screen hold usually outlasts a few looks, so look less often.
            let pause_ms = if hold.is_some() { 1000 } else { 250 };
            tokio::time::sleep(Duration::from_millis(pause_ms)).await;
        }
    }

    pub(super) async fn start_launch(&self, run: Run) {
        let fail = |detail: String, no_herdr_launch_attempt| {
            self.set(&run.id, |r| {
                r.status = RunStatus::Failed;
                r.detail = detail;
                r.start_refused_before_input = false;
                r.no_herdr_launch_attempt = no_herdr_launch_attempt;
            })
        };
        // A resume continues a run whose first agent ran, so a refusal before
        // anything reaches Herdr does not prove the run never started.
        let is_resume = resume_request(&run).is_some();
        let refuse = |detail: String| fail(detail, !is_resume);
        let herdr = match self.endpoint_for_run(&run) {
            Ok(h) => h,
            Err(e) => return refuse(format!("{e:#}")),
        };
        let remote = matches!(herdr, Herdr::Remote(_));
        let mut setup = if remote {
            match herdr.prepare_run(&run).await {
                Ok(setup) => setup,
                Err(e) => {
                    return refuse(format!(
                        "could not prepare execution-host MCP: {}",
                        e.message
                    ))
                }
            }
        } else {
            match crate::mcp::launch_setup_for_run_scoped(
                &self.mcp.dir,
                &self.mcp.exe,
                &self.mcp.socket,
                &run,
                None,
            ) {
                Ok(setup) => setup,
                Err(e) => return refuse(format!("could not prepare MCP configuration: {e:#}")),
            }
        };
        if let Some(model) = run
            .launch
            .as_ref()
            .and_then(|settings| settings.model.as_ref())
        {
            if let Some(config) = setup.opencode_config.as_mut() {
                // The OpenCode TUI reads its model from the per-tab config.
                config.insert("model".into(), serde_json::json!(model));
            } else if run.cli != "opencode" {
                setup.args.extend(["--model".into(), model.clone()]);
            }
        }
        let (workspace, grouping_note) = match self.workspace_placement(&run, &herdr).await {
            Placement::Workspace(id) => (id, String::new()),
            Placement::Refused(reason) => return refuse(reason),
            Placement::Ungrouped(reason) => {
                let workspace = match herdr.panes().await {
                    Ok(p) => p.into_iter().find_map(|p| p.workspace_id),
                    Err(e) => return refuse(format!("Herdr unavailable: {}", e.message)),
                };
                let Some(workspace) = workspace else {
                    return refuse("the Herdr session has no workspace to launch into".into());
                };
                (
                    workspace,
                    format!(" (workspace grouping skipped: {reason})"),
                )
            }
        };
        let agent_args = setup.args;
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
            return refuse(detail);
        }
        let label = continuation_label(&run);
        // Recorded before the request: the name can change before an
        // unconfirmed create is looked up, and the lookup must use this label.
        // A label that cannot be saved refuses the launch, as after a lost
        // reply and a hub restart the tab would be looked up under another label.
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
            return refuse(format!(
                "the run state could not be saved ({e:#}); nothing was sent to Herdr"
            ));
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
                &run.cli,
                setup.opencode_config,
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
                    let mut unbound_detail = "Resume outcome unknown: no current process-bound original UUID. Inspect the provisional pane; nothing will be repeated";
                    if run.cli == "codex" {
                        unbound_detail = "Codex reports its conversation only after a first message: send one in the pane and Drover finishes the Resume. No task was sent";
                        // The owner has to act while the wait is still running.
                        self.set(&run.id, |r| r.detail = unbound_detail.into());
                    }
                    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
                    while tokio::time::Instant::now() < deadline {
                        match self.confirm_resume_binding(&run.id).await {Ok(true)=>return,Ok(false)=>{},Err(error)=>return self.set(&run.id,|r|{r.status=RunStatus::Unknown;r.detail=format!("Resume identity remains unknown: {error:#}. Nothing will be repeated");})};
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    self.set(&run.id, |r| {
                        r.status = RunStatus::Unknown;
                        r.detail = unbound_detail.into();
                    });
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
                if let Some(screen) = screen
                    .ok()
                    .filter(|s| run.cli == "claude" && is_trust_dialog(s))
                {
                    return self.await_trust(&herdr, &run, &tab.pane_id, &screen).await;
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
}
