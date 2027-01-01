use super::*;
use crate::state::test_clock::SteppedClock;

pub(super) fn hub(dir: &Path) -> Arc<Hub> {
    let mut store = Store::open(dir.join("state.json")).unwrap();
    store.data.local_herdr_target = Some(crate::herdr::HerdrTarget::tui("none"));
    store.data.hub_cli = Some(crate::build_commander::HubCli {
        exe: "drover".into(),
        socket: dir.join("hub.sock"),
    });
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
        host_reading: Default::default(),
        host_snapshot: Mutex::new(None),
        github_observations: tokio::sync::Mutex::new(()),
        github_session: Default::default(),
        github_checked: Default::default(),
        github_pressed: Default::default(),
        reconcile_retries: Default::default(),
        absences: Default::default(),
        returns: Default::default(),
        source_launches: Default::default(),
        tab_renames: Default::default(),
        tab_rename_retries: Default::default(),
        source_observations: Mutex::new(HashMap::new()),
        local_map_reads: Arc::default(),
        active_waits: Mutex::new(HashMap::new()),
        resuming_prompts: Mutex::new(HashSet::new()),
        screen_holds: Default::default(),
        wake_claim_failures_logged: Mutex::default(),
        history_reader: Arc::new(tokio::sync::Mutex::new(crate::history::Reader::default())),
    })
}

pub(super) fn authentication_hub(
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

/// Enables the controls the real check refuses only for want of a native
/// process proof, for the life of the guard.
pub(super) struct UnprovenControls;
impl UnprovenControls {
    pub(super) fn enabled() -> Self {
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
pub(super) struct PromptRig {
    pub(super) hub: Arc<Hub>,
    pub(super) dir: tempfile::TempDir,
    pub(super) run: String,
    _clock: SteppedClock,
}
impl PromptRig {
    pub(super) fn new(status: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let clock = SteppedClock::start();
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
                "#!/bin/sh\nif [ \"$3 $4\" = 'api snapshot' ] && [ -e '{d}/closed' ]; then\n echo '{{\"panes\":[]}}'\nelif [ \"$3 $4\" = 'pane process-info' ]; then\n echo '{{\"result\":{{\"process_info\":{{\"foreground_processes\":[{{\"name\":\"claude\"}}]}}}}}}'\nelif [ \"$3 $4\" = 'agent read' ] || [ \"$3 $4\" = 'pane read' ]; then\n cat '{d}/screen' 2>/dev/null || true\nelif [ \"$3 $4\" = 'api snapshot' ]; then\n printf '{{\"panes\":[{{\"pane_id\":\"p0\",\"terminal_id\":\"t0\",\"agent\":\"claude\",\"agent_session\":\"s0\",\"agent_status\":\"%s\"}}],\"agents\":[%s]}}\\n' \"$(cat '{d}/status')\" \"$(cat '{d}/turns' 2>/dev/null)\"\nelse\n echo \"$*\" >> '{d}/calls'\n [ \"$3 $4\" = 'pane close' ] && [ ! -e '{d}/fail' ] && touch '{d}/closed'\n echo \"ARGC=$# TEXT=$6\" >> '{d}/argv'\n [ -e '{d}/jam' ] && mkdir '{d}/state.json.tmp'\n [ -e '{d}/slow' ] && exec sleep 30\n [ -e '{d}/fail' ] && exit 3\n echo '{{}}'\nfi\n",
                d = dir.path().display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
        let rig = Self {
            hub,
            dir,
            run,
            _clock: clock,
        };
        rig.status(status);
        rig.claude_box("❯\u{a0}");
        rig
    }
    /// Show Claude Code's input box holding `input`, its prompt mark included.
    pub(super) fn claude_box(&self, input: &str) {
        let rule = "─".repeat(20);
        self.claude_screen(&format!("{rule}\n{input}\n{rule}\n"));
    }
    pub(super) fn claude_screen(&self, screen: &str) {
        std::fs::write(self.dir.path().join("screen"), screen).unwrap();
    }

    pub(super) fn status(&self, status: &str) {
        std::fs::write(self.dir.path().join("status"), status).unwrap();
    }
    /// Herdr's turn counters for the pane: its latest state change, and the
    /// state change that last completed a turn.
    pub(super) fn turns(&self, state_change_seq: u64, completion_seq: u64) {
        std::fs::write(
            self.dir.path().join("turns"),
            format!(r#"{{"pane_id":"p0","state_change_seq":{state_change_seq},"completion_seq":{completion_seq}}}"#),
        )
        .unwrap();
    }
    pub(super) fn closes(&self) -> usize {
        std::fs::read_to_string(self.dir.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("pane close"))
            .count()
    }
    /// The run's Exit was observed: the agent is gone from its pane.
    pub(super) fn confirm_exit(&self) {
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
    pub(super) fn fail_sends(&self) {
        std::fs::write(self.dir.path().join("fail"), "").unwrap();
    }
    pub(super) fn sends(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("agent prompt"))
            .map(str::to_owned)
            .collect()
    }
    pub(super) async fn send(
        &self,
        id: &str,
        text: &str,
    ) -> Result<Vec<crate::state::DeliveryView>> {
        match self.hub.queue_owner_prompt(&self.run, id, text).await? {
            Response::OwnerPrompts { owner_prompts, .. } => Ok(owner_prompts),
            _ => unreachable!(),
        }
    }
    pub(super) fn states(&self) -> Vec<(String, DeliveryState)> {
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
    pub(super) fn settle(&self) {
        for d in &mut self.hub.store.lock().unwrap().data.deliveries {
            d.updated_ms = crate::state::now_ms() - 10_000;
        }
    }
}

/// A failed, never-started Map run whose ticket claim sits on `host`.
pub(super) fn failed_map_run(hub: &Hub, host: &str) -> String {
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
