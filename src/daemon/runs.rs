use super::*;

#[cfg(test)]
mod tests;

/// A detached map's claims were released by the owner, and an archived map is
/// frozen until Restore, so neither raises a claim reminder for its exited runs.
pub(super) fn claim_attention(data: &crate::state::StateData, run: &Run) -> bool {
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

impl Hub {
    pub(super) async fn view(
        &self,
        mut run: Run,
        panes: &Result<Vec<Pane>, HerdrError>,
    ) -> RunView {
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
    pub(super) fn record_run_observation(
        &self,
        expected: &Run,
        panes: &Result<Vec<Pane>, HerdrError>,
    ) -> Result<Run> {
        self.record_observation(expected, panes, true)
    }
    /// Read-only views reconcile approval and attention but never record an
    /// exit: a GET must not persist state that authorizes archive or disables controls.
    pub(super) fn record_view_observation(
        &self,
        expected: &Run,
        panes: &Result<Vec<Pane>, HerdrError>,
    ) -> Result<Run> {
        self.record_observation(expected, panes, false)
    }
    pub(super) fn record_observation(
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
    pub(super) fn record_attention_observation(
        &self,
        host: &str,
        panes: &Result<Vec<Pane>, HerdrError>,
    ) {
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
    pub(super) fn recorded_run(&self, id: &str) -> Result<Run> {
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

    pub(super) fn set(&self, id: &str, f: impl FnOnce(&mut Run)) {
        // A poisoned lock still guards consistent data: runs are updated whole.
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = store.update_run(id, f) {
            eprintln!("could not save run {id}: {e:#}");
        }
    }
}
