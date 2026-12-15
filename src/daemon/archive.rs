use super::*;

#[cfg(test)]
mod tests;

pub(super) enum TerminalAbsence {
    Gone,
    GoneOrExitedShell,
}

const SPOKE_NOT_CHECKED: &str = "not checked: spoke unreachable";

/// A verified exit is finished (pane closed, run archived) only while it is this recent.
const EXIT_FINISH_WINDOW_MS: u64 = 10 * 60_000;

impl Hub {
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

    pub(super) fn stale_notice(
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
    pub(super) async fn check_terminal_absence(
        &self,
        run: &Run,
        absence: TerminalAbsence,
    ) -> Result<()> {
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

    pub(super) async fn archive_run(&self, id: &str, anyway: bool) -> Result<Run> {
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
    pub(super) async fn archive_run_unverified(&self, id: &str) -> Result<Run> {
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

    pub(super) fn recheck_run_identity(store: &Store, run: &Run) -> Result<()> {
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

    /// Proves the recorded terminal is gone or an exited shell. The reason is
    /// neutral: each caller (archive, resume, deletion) names its own action.
    pub(super) async fn verify_archive_absence(&self, run: &Run) -> Result<()> {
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
    pub(super) fn validate_recorded_endpoint(
        &self,
        data: &crate::state::StateData,
        run: &Run,
    ) -> Result<()> {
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

    pub(super) async fn set_scope_archived(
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
    pub(super) async fn set_scope_archived_with(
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
    pub(super) async fn preview_deletion(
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
    pub(super) async fn delete_records(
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
    pub(super) fn deletion_error(
        &self,
        error: anyhow::Error,
        target: &crate::deletion::Target,
    ) -> Response {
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
}
