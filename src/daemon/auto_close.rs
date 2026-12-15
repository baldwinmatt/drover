use super::*;

#[cfg(test)]
mod tests;

impl Hub {
    /// Always reads the original registered authority; cached status alone never closes a run.
    pub(super) async fn auto_close_ticket(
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
    pub(super) fn auto_close_enabled(
        config: &crate::settings::Config,
        data: &crate::state::StateData,
        run: &Run,
    ) -> bool {
        data.workstreams
            .iter()
            .find(|w| w.id == run.workstream_id)
            .is_some_and(|w| config.auto_close(&w.project_id, &w.id))
    }
    pub(super) fn auto_close_evidence_current(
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
    pub(super) fn auto_close_evaluation(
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
    pub(super) fn reconcile_auto_close_attempt(&self, id: &str) -> Result<Run> {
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
    pub(super) async fn auto_close_tick(&self) {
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
    pub(super) async fn keep_auto_close_open(
        &self,
        id: &str,
        expected_started_ms: u64,
    ) -> Result<Run> {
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
    pub(super) async fn auto_close_execute(
        &self,
        id: &str,
        expected_started_ms: u64,
    ) -> Result<Run> {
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
}
