use super::*;

#[cfg(test)]
mod tests;

impl Hub {
    pub(super) async fn continuation_preview(
        &self,
        id: &str,
        action: crate::continuation::Action,
    ) -> Result<crate::continuation::Preview> {
        let (run, _) = self.observe_run(id).await?;
        self.verify_archive_absence(&run)
            .await
            .map_err(|e| anyhow::anyhow!("Continuation refused: {e:#}"))?;
        let store = self.store.lock().unwrap();
        self.validate_recorded_endpoint(&store.data, &run)?;
        crate::continuation::preview(&store.data, &run, action)
    }
    pub(super) async fn confirm_resume_binding(&self, id: &str) -> Result<bool> {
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
    pub(super) async fn continuation_status(
        self: &Arc<Self>,
        request: &str,
    ) -> Result<Option<Run>> {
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
            self.rename_settled_tab(&run.id);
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
            self.rename_settled_tab(&run.id);
        }
        Ok(Some(run))
    }
    pub(super) async fn continue_run(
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
                    hub.rename_settled_tab(&id);
                });
            }
        }
        Ok(run)
    }
}

/// The request of the latest continuation when it is a resume.
pub(super) fn resume_request(run: &Run) -> Option<&str> {
    run.continuations
        .last()
        .filter(|a| a.preview.action == crate::continuation::Action::Resume)
        .map(|a| a.request_id.as_str())
}

/// The label the next create for this run uses: a resume tab adds the request.
pub(super) fn continuation_label(run: &Run) -> String {
    match resume_request(run) {
        Some(request) => format!("{} resume {request}", launch_tab_label(run)),
        None => launch_tab_label(run),
    }
}

/// The label the latest create for this run was made with, for finding a tab
/// whose creation outcome is unknown.
pub(super) fn recorded_continuation_label(run: &Run) -> String {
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

/// Herdr refused the launch line before queuing input, so the command never ran.
/// A fresh start is then proven never started. A resume reuses a run whose
/// original agent did run, so it records the failure without that proof.
pub(super) fn record_line_limit_refusal(run: &mut Run, resumed: bool, message: &str) {
    run.status = RunStatus::Failed;
    run.start_refused_before_input = !resumed;
    run.detail = format!(
        "{} refused before any input reached the shell: {message}",
        if resumed { "Resume" } else { "Launch" }
    );
}
