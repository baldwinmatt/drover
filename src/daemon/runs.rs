use super::*;
use std::time::Instant;

#[cfg(test)]
mod tests;

/// What an observation of a run may record.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Observation {
    /// A read-only view: never records an exit or replaces a run.
    Read,
    /// A control or continuation read: may record a verified exit, never a replacement.
    RecordExit,
    /// The monitor poll and the host attention observation: may also adopt a
    /// cleared conversation in place.
    Poll,
}
/// Whether an observation made of `a` still applies to `b`.
fn same_binding(a: &Run, b: &Run) -> bool {
    use crate::run_controls::Identity;
    Identity::of(a, String::new()) == Identity::of(b, String::new())
}

impl Observation {
    fn may_record_exit(self) -> bool {
        self != Self::Read
    }
    fn may_replace(self) -> bool {
        self == Self::Poll
    }
}

/// The label a live-tab rename gives the run's tab, and whether it belongs in
/// `resume_tab_label` (the tab is a resume's) or `tab_label`.
/// Decided by the resume the tab belongs to (`Run::held_resume`), so a resume
/// label is never written into `tab_label` and is recorded even when none was
/// recorded before.
fn renamed_label_slot(run: &Run) -> (String, bool) {
    (
        super::continuation::continuation_label(run),
        uses_resume_label(run),
    )
}

fn uses_resume_label(run: &Run) -> bool {
    super::continuation::resume_request(run).is_some()
}

/// The label last recorded in the slot `renamed_label_slot` picks.
fn recorded_tab_label(run: &Run) -> Option<&str> {
    if uses_resume_label(run) {
        run.resume_tab_label.as_deref()
    } else {
        run.tab_label.as_deref()
    }
}

/// The first wait before a tab rename is asked again, doubling up to the cap.
const TAB_RENAME_RETRY: Duration = Duration::from_secs(10);
const TAB_RENAME_RETRY_MAX: Duration = Duration::from_secs(300);

/// The label each run's tab was last asked to take and has not confirmed, so
/// that a gone pane or an unreachable spoke is not asked again on every pass.
/// Held in memory: a restarted hub asks again.
#[derive(Default)]
pub(super) struct TabRenameRetries(Mutex<HashMap<String, TabRenameRetry>>);

struct TabRenameRetry {
    label: String,
    due: Instant,
    delay: Duration,
}

impl TabRenameRetries {
    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, TabRenameRetry>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn due(&self, run_id: &str, label: &str) -> bool {
        self.entries()
            .get(run_id)
            .is_none_or(|retry| retry.label != label || retry.due <= Instant::now())
    }

    fn asked(&self, run_id: &str, label: &str) {
        let mut entries = self.entries();
        let delay = entries
            .get(run_id)
            .filter(|retry| retry.label == label)
            .map_or(TAB_RENAME_RETRY, |retry| {
                (retry.delay * 2).min(TAB_RENAME_RETRY_MAX)
            });
        entries.insert(
            run_id.to_string(),
            TabRenameRetry {
                label: label.to_string(),
                due: Instant::now() + delay,
                delay,
            },
        );
    }

    fn forget(&self, run_id: &str) {
        self.entries().remove(run_id);
    }
}

/// Whether the run's tab is settled enough to rename. A create in flight or
/// unconfirmed is looked up by its recorded label, and a refused Resume is
/// `Failed` on its provisional tab until the original record is restored.
fn has_settled_tab(run: &Run) -> bool {
    let refused_resume = run.status == RunStatus::Failed
        && run
            .continuations
            .last()
            .is_some_and(|a| a.preview.action == crate::continuation::Action::Resume);
    !matches!(run.status, RunStatus::Launching | RunStatus::Unknown) && !refused_resume
}

fn is_live(run: &Run) -> bool {
    run.archived_ms.is_none() && run.exited_ms.is_none()
}

fn same_pane(a: &Run, b: &Run) -> bool {
    a.host == b.host && a.herdr_session == b.herdr_session && a.pane_id == b.pane_id
}

/// Whether the tab of the run's pane is still this run's to name: a replaced
/// run shares it with its successor, and an exited run's pane may be a live or
/// a later run's by now.
fn owns_tab(data: &crate::state::StateData, run: &Run) -> bool {
    !data.superseded(run)
        && (run.exited_ms.is_none()
            || !data.runs.iter().any(|other| {
                other.id != run.id
                    && same_pane(other, run)
                    && (is_live(other) || other.created_ms > run.created_ms)
            }))
}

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
        let reread = self.reread_if_rebound(&mut run).await;
        let panes = reread.as_ref().unwrap_or(panes);
        // Summary/detail/background reads reconcile the same native evidence
        // as controls; opening a control sheet is never required to see exit.
        match self.record_view_observation(&run, panes) {
            Ok(updated) => run = updated,
            Err(error) => {
                eprintln!(
                    "could not save observed native state for {}: {error:#}",
                    run.id
                );
                if let Ok(current) = self.recorded_run(&run.id) {
                    if same_binding(&current, &run) {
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
                conversation_changed: false,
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
        let (owner_prompt_unknown, waits) = {
            let store = self.store.lock().unwrap();
            let unknown = store
                .data
                .deliveries
                .iter()
                .filter(|d| d.run_id == run.id && d.unresolved_unknown())
                .map(|d| d.request_id.clone())
                .collect();
            let waits = store.data.pending_waits(&run.id).cloned().collect();
            (unknown, waits)
        };
        if run.launch_prompt_outcome.is_none() {
            if let Some(hold) = self.screen_holds.lock().unwrap().get(&run.id) {
                run.detail = hold.waiting_detail(&run.cli);
            }
        }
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
            waits,
            owner_prompts: Vec::new(),
            send_control: None,
        }
    }

    /// `observe_run` for views, which hold panes already read and never fail:
    /// if the run was rebound since, moves `run` to the recorded binding and
    /// returns the host read again for it.
    pub(super) async fn reread_if_rebound(
        &self,
        run: &mut Run,
    ) -> Option<Result<Vec<Pane>, HerdrError>> {
        let mut reread = None;
        for _ in 0..2 {
            if !self.follow_binding(run) {
                break;
            }
            reread = Some(Box::pin(self.host_panes(&run.host)).await);
        }
        reread
    }

    /// Replaces `run` with its record if that is bound elsewhere. Synchronous, so
    /// no second `Run` is held in the request futures, which are near the stack limit.
    fn follow_binding(&self, run: &mut Run) -> bool {
        let store = self.store.lock().unwrap();
        let rebound = store
            .data
            .runs
            .iter()
            .find(|r| r.id == run.id && !same_binding(r, run));
        rebound.inspect(|r| run.clone_from(r)).is_some()
    }

    /// Reconcile only current, exact-target native evidence while the final
    /// Store lock is held. Observation and durability share one transaction.
    pub(super) fn record_run_observation(
        &self,
        expected: &Run,
        panes: &Result<Vec<Pane>, HerdrError>,
    ) -> Result<Run> {
        self.record_observation(expected, panes, Observation::RecordExit)
    }
    /// Records what the run's host shows now and returns the run with the panes read.
    /// The monitor may rebind a run while its host is being read (a restored terminal,
    /// say); those panes were read for the old binding, so the host is read again.
    pub(super) async fn observe_run(
        &self,
        id: &str,
    ) -> Result<(Run, Result<Vec<Pane>, HerdrError>)> {
        let mut retries = 2;
        loop {
            let run = self.recorded_run(id)?;
            let panes = self.host_panes(&run.host).await;
            match self.record_run_observation(&run, &panes) {
                Ok(observed) => return Ok((observed, panes)),
                Err(_) if retries > 0 && !same_binding(&self.recorded_run(id)?, &run) => {
                    retries -= 1;
                }
                Err(error) => return Err(error),
            }
        }
    }
    /// Read-only views reconcile approval and attention but never record an
    /// exit: a GET must not persist state that authorizes archive or disables controls.
    pub(super) fn record_view_observation(
        &self,
        expected: &Run,
        panes: &Result<Vec<Pane>, HerdrError>,
    ) -> Result<Run> {
        self.record_observation(expected, panes, Observation::Read)
    }
    /// The owner cleared the conversation in a pane Drover owns: the same pane,
    /// terminal and CLI now run a new conversation. Archives `current` and adopts
    /// the new one in one saved change, returning both runs. `None` when
    /// nothing applies, another live run already tracks the pane, or the change
    /// failed (logged; both runs stay as they were and the ordinary observation
    /// continues).
    pub(super) fn replace_cleared_conversation(
        &self,
        store: &mut Store,
        current: &Run,
        live: &[Pane],
        session: &str,
    ) -> Option<crate::state::Replacement> {
        if self
            .validate_recorded_endpoint(&store.data, current)
            .is_err()
        {
            return None;
        }
        // A restored run that was already replaced is history, not a candidate.
        if store.data.superseded(current) {
            return None;
        }
        let pane = crate::verify::cleared_conversation(current, live, session)?;
        let tracked = store.data.runs.iter().any(|r| {
            r.id != current.id
                && r.archived_ms.is_none()
                && r.exited_ms.is_none()
                && tracks_local_pane(r, pane, &self.herdr.session)
        });
        if tracked {
            return None;
        }
        match store.replace_conversation(&current.id, pane) {
            Ok(replacement) => Some(replacement),
            Err(error) => {
                eprintln!(
                    "could not adopt the cleared conversation of {}: {error:#}",
                    current.id
                );
                None
            }
        }
    }

    /// Reopen an exited run once two spaced snapshots show its conversation
    /// back, so a snapshot taken before the exit cannot undo it.
    fn reopen_returned(
        &self,
        store: &mut Store,
        current: Run,
        live: &[Pane],
        session: &str,
    ) -> Run {
        if current.exited_ms.is_none() {
            return current;
        }
        let returned = !store.data.superseded(&current)
            && self
                .validate_recorded_endpoint(&store.data, &current)
                .is_ok()
            && crate::verify::returned_conversation(&current, live, session)
            && !store.data.runs.iter().any(|other| {
                other.id != current.id && is_live(other) && same_pane(other, &current)
            });
        if !self
            .returns
            .observe(&current.id, returned, true, crate::state::now_ms())
        {
            return current;
        }
        match store.update_run(&current.id, Run::reopen_exited) {
            Ok(reopened) => reopened,
            Err(error) => {
                eprintln!("could not reopen resumed {}: {error:#}", current.id);
                current
            }
        }
    }

    pub(super) fn record_observation(
        &self,
        expected: &Run,
        panes: &Result<Vec<Pane>, HerdrError>,
        mode: Observation,
    ) -> Result<Run> {
        let endpoint = self.endpoint_for_run(expected).ok();
        let mut store = self.store.lock().unwrap();
        let index = store
            .data
            .runs
            .iter()
            .position(|r| r.id == expected.id)
            .context("unknown run")?;
        let mut current = store.data.runs[index].clone();
        anyhow::ensure!(
            same_binding(&current, expected),
            "Run identity changed during native observation"
        );
        if mode.may_replace() {
            if let (Some(endpoint), Ok(live)) = (&endpoint, panes) {
                current = self.reopen_returned(&mut store, current, live, &endpoint.session());
                if let Some(old) = self.replace_cleared_conversation(
                    &mut store,
                    &current,
                    live,
                    &endpoint.session(),
                ) {
                    return Ok(old.old);
                }
                if let Some(pane) =
                    crate::verify::restored_terminal(&current, live, &endpoint.session())
                {
                    let terminal = pane.terminal_id.clone();
                    match store.update_run(&current.id, |r| r.terminal_id = terminal) {
                        Ok(rebound) => current = rebound,
                        Err(error) => eprintln!(
                            "could not follow {} to its restored terminal: {error:#}",
                            current.id
                        ),
                    }
                }
            }
        }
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
            let confirmed = mode.may_record_exit()
                && self
                    .absences
                    .observe(&current.id, true, panes.is_ok(), crate::state::now_ms());
            if !confirmed {
                observation.withhold_absence();
            }
        } else if mode.may_record_exit() {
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
    /// Read the local panes and record what they show. Readers that arrive
    /// together share one snapshot, and it is recorded before the next read may
    /// start, so an older one never overwrites a newer one.
    pub(super) async fn observe_local_host(&self) -> Result<PaneSnapshot> {
        let observation = {
            let mut active = self.host_observations.lock().unwrap();
            active.upgrade().unwrap_or_else(|| {
                let observation = Arc::new(tokio::sync::OnceCell::new());
                *active = Arc::downgrade(&observation);
                observation
            })
        };
        // If the initializer is cancelled, one waiter performs the observation.
        let snapshot = observation
            .get_or_try_init(|| async {
                let _reading = self.host_reading.lock().await;
                // A read can miss what changed after it started, so a request
                // from here on waits for the next one.
                *self.host_observations.lock().unwrap() = Weak::new();
                let snapshot = self.herdr.panes().await;
                *self.host_snapshot.lock().unwrap() = Some(snapshot.clone());
                self.record_attention_observation(LOCAL_HOST, &snapshot);
                self.store
                    .lock()
                    .unwrap()
                    .observe_host(&self.herdr.session, snapshot.is_err())?;
                anyhow::Ok(snapshot)
            })
            .await?;
        Ok(snapshot.clone())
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
            if let Err(error) = self.record_observation(&run, panes, Observation::Poll) {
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

    /// After a run is renamed, give its own live Herdr tab the new label. The tab
    /// is found by the recorded pane and terminal in a fresh snapshot, never by
    /// title, so another tab with the same title is left alone. Cosmetic: every
    /// failure is only reported on stderr and the rename stands. The recorded
    /// label follows the live tab only after Herdr confirmed the rename, so an
    /// unconfirmed create is still found by the label it was made with.
    ///
    /// Renames of one run run one at a time and each works out its label from the
    /// run's current state once it holds the lock, so overlapping renames end with
    /// the tab and the recorded label on the latest name.
    ///
    /// A run still launching or unconfirmed is skipped, and a label already asked
    /// for waits for its retry (`TabRenameRetries`); `rename_stale_tabs` applies
    /// both later.
    pub(super) async fn rename_live_tab(&self, run_id: &str) {
        let lock = self
            .tab_renames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(run_id.to_string())
            .or_default()
            .clone();
        {
            let _turn = lock.lock().await;
            if let Err(why) = self.try_rename_live_tab(run_id).await {
                eprintln!("could not rename the Herdr tab of run {run_id}: {why}");
            }
        }
        self.release_tab_rename_lock(run_id, lock);
    }

    /// An owner's rename is asked at once, whatever an earlier attempt's retry
    /// is waiting for.
    pub(super) async fn rename_tab_for_owner(&self, run_id: &str) {
        self.tab_rename_retries.forget(run_id);
        self.rename_live_tab(run_id).await;
    }

    /// One monitor pass: brings the tab of each run up to date with a rename it
    /// has not had, whether the run was still unsettled, the hub stopped first or
    /// Herdr refused. Spawned, so the pass never waits for Herdr or a spoke.
    pub(super) fn rename_stale_tabs(self: &Arc<Self>) {
        let stale: Vec<String> = {
            let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            let data = &store.data;
            data.runs
                .iter()
                .filter(|run| {
                    run.archived_ms.is_none()
                        && has_settled_tab(run)
                        && run.pane_id.is_some()
                        && run.terminal_id.is_some()
                        && recorded_tab_label(run).is_some_and(|recorded| {
                            let (label, _) = renamed_label_slot(run);
                            recorded != label && self.tab_rename_retries.due(&run.id, &label)
                        })
                        && owns_tab(data, run)
                })
                .map(|run| run.id.clone())
                .collect()
        };
        for run_id in stale {
            let hub = self.clone();
            tokio::spawn(async move { hub.rename_live_tab(&run_id).await });
        }
    }

    /// Drop this caller's clone of the run's lock and, if only the map holds it
    /// now, remove the entry. The clone is dropped while the map mutex is held,
    /// and waiters clone under that same mutex, so overlapping callers cannot each
    /// leave the other's clone behind and no waiter is orphaned by the removal.
    fn release_tab_rename_lock(&self, run_id: &str, lock: Arc<tokio::sync::Mutex<()>>) {
        let mut locks = self.tab_renames.lock().unwrap_or_else(|e| e.into_inner());
        drop(lock);
        if locks.get(run_id).is_some_and(|l| Arc::strong_count(l) == 1) {
            locks.remove(run_id);
        }
    }

    async fn try_rename_live_tab(&self, run_id: &str) -> Result<(), String> {
        let run = self.recorded_run(run_id).map_err(|e| e.to_string())?;
        if !has_settled_tab(&run) {
            return Ok(());
        }
        if !owns_tab(
            &self.store.lock().unwrap_or_else(|e| e.into_inner()).data,
            &run,
        ) {
            return Ok(());
        }
        let (label, resumed) = renamed_label_slot(&run);
        if recorded_tab_label(&run) == Some(label.as_str()) {
            return Ok(());
        }
        let (Some(pane), Some(terminal)) = (run.pane_id.clone(), run.terminal_id.clone()) else {
            return Ok(());
        };
        if !self.tab_rename_retries.due(run_id, &label) {
            return Ok(());
        }
        self.tab_rename_retries.asked(run_id, &label);
        let herdr = self.endpoint_for_run(&run).map_err(|e| e.to_string())?;
        let panes = self
            .host_panes(&run.host)
            .await
            .map_err(|e| e.message.to_string())?;
        let Some(tab) = panes
            .iter()
            .find(|p| p.pane_id == pane && p.terminal_id.as_deref() == Some(terminal.as_str()))
            .and_then(|p| p.tab_id.clone())
        else {
            // The recorded pane is gone or is another terminal's now.
            return Ok(());
        };
        herdr
            .rename_tab(
                &tab,
                &label,
                crate::host::RequestIdentity {
                    id: &format!("{}:rename", run.id),
                    spoke: run.spoke_id.as_deref(),
                    session: &run.herdr_session,
                    target: run.herdr_target.as_ref(),
                },
            )
            .await
            .map_err(|e| format!("{}: {}", e.kind, e.message))?;
        self.tab_rename_retries.forget(run_id);
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .update_run(run_id, |r| {
                let slot = if resumed {
                    &mut r.resume_tab_label
                } else {
                    &mut r.tab_label
                };
                *slot = Some(label);
            })
            .map(|_| ())
            .map_err(|e| format!("renamed, but the new label was not saved: {e:#}"))
    }

    pub(super) fn set(&self, id: &str, f: impl FnOnce(&mut Run)) {
        // A poisoned lock still guards consistent data: runs are updated whole.
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = store.update_run(id, f) {
            eprintln!("could not save run {id}: {e:#}");
        }
    }
}
