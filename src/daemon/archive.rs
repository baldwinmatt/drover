use super::*;

#[cfg(test)]
mod tests;

pub(super) enum TerminalAbsence {
    Gone,
    GoneOrExitedShell,
}

/// Something native that Archive could not rule out. Becomes a warning.
#[derive(Debug)]
pub(super) struct Finding {
    pub code: &'static str,
    pub detail: String,
    /// Read-only evidence when the process could not be verified.
    pub evidence: Option<crate::state::ArchiveOverrides>,
}

/// The host pane snapshots read so far, one per host.
#[derive(Default)]
struct PaneSnapshots(HashMap<String, Result<Vec<Pane>, HerdrError>>);

impl PaneSnapshots {
    async fn read(&mut self, hub: &Hub, run: &Run) -> &Result<Vec<Pane>, HerdrError> {
        if !self.0.contains_key(&run.host) {
            let panes = hub.archive_panes(run).await;
            self.0.insert(run.host.clone(), panes);
        }
        &self.0[&run.host]
    }
}

/// What an archive attempt decided.
pub(super) enum ArchiveOutcome {
    Archived(Box<Run>),
    /// Nothing changed: the owner must confirm these warnings first.
    NeedsAcknowledgement(Vec<crate::lifecycle::ArchiveWarning>),
}

/// What a scope archive decided.
pub(super) enum ScopeOutcome {
    Done,
    NeedsAcknowledgement(Vec<crate::lifecycle::ArchiveWarning>),
}

impl Finding {
    fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
            evidence: None,
        }
    }
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}
impl std::error::Error for Finding {}

/// Bounds how long one bulk request holds its caller.
fn ensure_bulk_size(runs: usize) -> Result<()> {
    anyhow::ensure!(
        runs <= crate::run_list::LARGEST_PAGE,
        "one bulk archive request holds at most {} runs",
        crate::run_list::LARGEST_PAGE
    );
    Ok(())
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
                "Archive: changes Drover's records only; a process may still be running; you confirm that in the same action"
                    .into(),
                "Close the pane yourself in Herdr if you want the process gone".into(),
            ],
        })
    }

    /// Read-only evidence for archiving a run without verifying its process.
    /// `Ok(None)` means the run is verifiable and the normal checks apply.
    /// An error is a live matching pane, an unclear identity or an unreadable
    /// session: each is a warning of its own. Never sends input to or closes
    /// any pane.
    /// The host's panes as Archive may read them: a local host through Herdr,
    /// and a remote run never (no remote call is made).
    async fn archive_panes(&self, run: &Run) -> Result<Vec<Pane>, HerdrError> {
        if run.host == LOCAL_HOST {
            self.host_panes(&run.host).await
        } else {
            Err(HerdrError {
                kind: "host_unreachable".into(),
                message: SPOKE_NOT_CHECKED.into(),
            })
        }
    }

    async fn stale_evidence(
        &self,
        run: &Run,
    ) -> std::result::Result<Option<(&'static str, crate::state::ArchiveOverrides)>, Finding> {
        let panes = self.archive_panes(run).await;
        self.stale_evidence_with(run, &panes).await
    }

    /// [`Self::stale_evidence`] over a snapshot the caller already read.
    async fn stale_evidence_with(
        &self,
        run: &Run,
        panes: &Result<Vec<Pane>, HerdrError>,
    ) -> std::result::Result<Option<(&'static str, crate::state::ArchiveOverrides)>, Finding> {
        let Some(kind) = self.stale_kind(run, panes) else {
            if let (LOCAL_HOST, Err(e)) = (run.host.as_str(), panes) {
                return Err(Finding::new(
                    "host_unreachable",
                    format!("the current Herdr state is unknown ({})", e.message),
                ));
            }
            return Ok(None);
        };
        let recorded = run
            .herdr_target
            .as_ref()
            .ok_or_else(|| {
                Finding::new(
                    "host_unreachable",
                    "run target is uncertain; no fallback was attempted",
                )
            })?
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
                        Ok(_) => {
                            return Err(Finding::new(
                                "live_pane",
                                format!("The recorded session '{recorded}' still shows this run's pane"),
                            ))
                        }
                        Err(v) if v.terminal_absent => {
                            "terminal absent from the recorded session".into()
                        }
                        Err(v) => {
                            return Err(Finding::new(
                                "pane_identity_unclear",
                                format!(
                                    "the recorded session '{recorded}' still shows this terminal ({})",
                                    v.reason
                                ),
                            ))
                        }
                    },
                    Err(e) if e.kind == crate::herdr::SERVER_NOT_RUNNING => {
                        "recorded session not running".into()
                    }
                    Err(e) => {
                        return Err(Finding::new(
                            "host_unreachable",
                            format!(
                                "the recorded session '{recorded}' could not be read ({}), so Drover cannot tell whether its pane is gone",
                                e.kind
                            ),
                        ))
                    }
                }
            }
        };
        Ok(Some((
            kind.as_str(),
            crate::state::ArchiveOverrides {
                codes: Vec::new(),
                kind: kind.as_str().into(),
                recorded_session: recorded,
                current_target: self.current_session_label(run),
                probe,
                at_ms: crate::state::now_ms(),
            },
        )))
    }

    /// Everything native that stops Drover proving this run's process is gone,
    /// from read-only host state. Sends no input, closes no pane, calls no
    /// remote host. Empty means the pane is verified absent.
    async fn native_findings(&self, run: &Run) -> Vec<Finding> {
        self.native_findings_in(run, &mut PaneSnapshots::default())
            .await
    }

    /// [`Self::native_findings`] reading each host's panes at most once
    /// through `snapshots`, so a scope archive reads a host once, not per run.
    async fn native_findings_in(&self, run: &Run, snapshots: &mut PaneSnapshots) -> Vec<Finding> {
        let mut out = Vec::new();
        let never_started_without_pane =
            run.proven_never_started() && run.pane_id.is_none() && run.terminal_id.is_none();
        if !never_started_without_pane
            && run.status != RunStatus::Running
            && !run.start_refused_before_input
        {
            out.push(Finding::new(
                "launch_unproven",
                if run.status == RunStatus::Launching {
                    "The launch is still in progress and may start an agent in this run after it is archived."
                } else {
                    "Drover cannot prove that no agent process started for this launch."
                },
            ));
            if run.terminal_id.is_none() {
                return out;
            }
        }
        if never_started_without_pane {
            // Recorded proof that nothing started, and no pane to look for.
            return out;
        }
        if run.terminal_id.is_none() {
            out.push(Finding::new(
                "launch_unproven",
                "No terminal was recorded for this run, so its process cannot be checked.",
            ));
            return out;
        }
        // One read serves both the staleness decision and the pane match.
        let panes = snapshots.read(self, run).await;
        if self.stale_kind(run, panes).is_some() {
            match self.stale_evidence_with(run, panes).await {
                Ok(Some((code, evidence))) => out.push(Finding {
                    evidence: Some(evidence.clone()),
                    ..Finding::new(
                        code,
                        format!(
                            "A process may still be running in Herdr session '{}' (current target {}). {}",
                            evidence.recorded_session, evidence.current_target, evidence.probe
                        ),
                    )
                }),
                Ok(None) => {}
                Err(f) => out.push(f),
            }
            return out;
        }
        let panes = match panes {
            Ok(panes) => panes,
            Err(e) => {
                out.push(Finding::new(
                    "host_unreachable",
                    format!("Drover could not read the host's state ({})", e.message),
                ));
                return out;
            }
        };
        let endpoint = match self.endpoint_for_run(run) {
            Ok(endpoint) => endpoint,
            Err(e) => {
                out.push(Finding::new("host_unreachable", format!("{e:#}")));
                return out;
            }
        };
        let session = endpoint.session();
        match matching_instance(run, panes, &session) {
            Ok(_) => out.push(Finding::new(
                "live_pane",
                "The run's pane is still open in Herdr. Archive does not close it; use Exit to stop the agent.",
            )),
            Err(v) if v.terminal_absent => {}
            Err(_)
                if run.exited_ms.is_some()
                    && crate::verify::cli_absent_in_recorded_terminal(run, panes, &session) => {}
            // A refused start left an idle shell; an agent started in it warns.
            Err(_) if crate::verify::idle_shell_in_recorded_terminal(run, panes, &session) => {}
            Err(v) => out.push(Finding::new("pane_identity_unclear", v.reason.to_string())),
        }
        out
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

    /// Archive one run. Every reason Drover cannot prove the run is finished
    /// and gone is a warning, never a refusal: the owner confirms the list in
    /// the same action by echoing each warning's key in `acknowledged`.
    /// Without that, nothing changes and the list comes back. Archive reads host
    /// state only: it sends no input, closes no pane and never releases or
    /// edits a map ticket.
    pub(super) async fn archive_run(
        &self,
        id: &str,
        acknowledged: &[String],
    ) -> Result<ArchiveOutcome> {
        let run = self.recorded_run(id)?;
        if run.archived_ms.is_some() {
            return Ok(ArchiveOutcome::Archived(Box::new(run)));
        }
        let findings = self.native_findings(&run).await;
        self.commit_run_archive(&run, findings, |warnings| {
            warnings.iter().all(|w| acknowledged.contains(&w.key))
        })
        .await
    }

    /// The locked half of a run archive. `read` is the run as it was when its
    /// host findings were read; `confirmed` judges the warnings as they are now.
    async fn commit_run_archive(
        &self,
        read: &Run,
        findings: Vec<Finding>,
        confirmed: impl FnOnce(&[crate::lifecycle::ArchiveWarning]) -> bool,
    ) -> Result<ArchiveOutcome> {
        let _guard = self.interactions.lock().await;
        let mut store = self.store.lock().unwrap();
        let (warnings, overrides) = self.current_warnings(&store, read, findings)?;
        if !confirmed(&warnings) {
            return Ok(ArchiveOutcome::NeedsAcknowledgement(warnings));
        }
        Ok(ArchiveOutcome::Archived(Box::new(
            store.set_run_archived(&read.id, true, overrides)?,
        )))
    }

    /// The warnings of `read` as the run is recorded now.
    fn current_warnings(
        &self,
        store: &Store,
        read: &Run,
        findings: Vec<Finding>,
    ) -> Result<(
        Vec<crate::lifecycle::ArchiveWarning>,
        Option<crate::state::ArchiveOverrides>,
    )> {
        // A change during the asynchronous host read invalidates what it saw.
        Self::recheck_run_identity(store, read)?;
        let current = store
            .data
            .runs
            .iter()
            .find(|r| r.id == read.id)
            .context("unknown run")?;
        Ok(self.collect_warnings(&store.data, current, findings))
    }

    /// A run a bulk request names, if it can still be archived.
    fn unarchived_run(&self, id: &str) -> Result<Run> {
        let run = self.recorded_run(id)?;
        anyhow::ensure!(run.archived_ms.is_none(), "Already archived");
        Ok(run)
    }

    /// [`Self::archive_run`]'s warnings for each run, without archiving any.
    pub(super) async fn preview_archive_runs(
        &self,
        ids: &[String],
    ) -> Result<Vec<crate::lifecycle::ArchivePreview>> {
        ensure_bulk_size(ids.len())?;
        let mut snapshots = PaneSnapshots::default();
        let mut previews = Vec::new();
        for id in ids {
            let mut preview = crate::lifecycle::ArchivePreview {
                run_id: id.clone(),
                run_name: self.bulk_run_name(id),
                warnings: Vec::new(),
                problem: None,
            };
            let warnings = match self.unarchived_run(id) {
                Ok(run) => {
                    let findings = self.native_findings_in(&run, &mut snapshots).await;
                    let store = self.store.lock().unwrap();
                    self.current_warnings(&store, &run, findings)
                }
                Err(e) => Err(e),
            };
            match warnings {
                Ok((warnings, _)) => preview.warnings = warnings,
                Err(e) => preview.problem = Some(format!("{e:#}")),
            }
            previews.push(preview);
        }
        Ok(previews)
    }

    /// The run's display name, or its ID when it is unknown.
    fn bulk_run_name(&self, id: &str) -> String {
        self.recorded_run(id)
            .map_or_else(|_| id.to_owned(), |run| run.display_name())
    }

    /// Archive runs one by one. Unlike a single archive, a run is archived only
    /// if its warnings are exactly the confirmed ones: one that went away is as
    /// much a change as a new one. One run's outcome does not affect another's.
    pub(super) async fn archive_runs(
        &self,
        runs: &[crate::lifecycle::ConfirmedArchive],
    ) -> Result<Vec<crate::lifecycle::ArchiveResult>> {
        use crate::lifecycle::BulkOutcome;
        ensure_bulk_size(runs.len())?;
        let mut results = Vec::new();
        for confirmed in runs {
            let run_name = self.bulk_run_name(&confirmed.run_id);
            let outcome = match self.unarchived_run(&confirmed.run_id) {
                Ok(run) => {
                    // Read afresh: a snapshot shared by the batch would age while
                    // earlier runs are archived, and could miss a returned pane.
                    let findings = self.native_findings(&run).await;
                    self.commit_run_archive(&run, findings, |warnings| {
                        let now: HashSet<&String> = warnings.iter().map(|w| &w.key).collect();
                        now == confirmed.acknowledged.iter().collect()
                    })
                    .await
                }
                Err(e) => Err(e),
            };
            results.push(crate::lifecycle::ArchiveResult {
                run_id: confirmed.run_id.clone(),
                run_name,
                outcome: match outcome {
                    Ok(ArchiveOutcome::Archived(_)) => BulkOutcome::Archived,
                    Ok(ArchiveOutcome::NeedsAcknowledgement(warnings)) => {
                        BulkOutcome::Changed { warnings }
                    }
                    Err(e) => BulkOutcome::Failed {
                        error: format!("{e:#}"),
                    },
                },
            });
        }
        Ok(results)
    }

    /// Native findings and record warnings for one run, and what to record
    /// when the owner confirms them. When the pane was verified absent, the
    /// recorded endpoint must still be the one that was read; if it changed, that
    /// is a `host_unreachable` warning, never a refusal.
    fn collect_warnings(
        &self,
        data: &crate::state::StateData,
        run: &Run,
        mut findings: Vec<Finding>,
    ) -> (
        Vec<crate::lifecycle::ArchiveWarning>,
        Option<crate::state::ArchiveOverrides>,
    ) {
        use crate::lifecycle::ArchiveWarning;
        if findings.is_empty() && run.terminal_id.is_some() {
            if let Err(error) = self.validate_recorded_endpoint(data, run) {
                findings.push(Finding::new(
                    "host_unreachable",
                    format!("The recorded host changed while Drover read it ({error})"),
                ));
            }
        }
        let evidence = findings.iter().find_map(|f| f.evidence.clone());
        let mut warnings: Vec<ArchiveWarning> = findings
            .into_iter()
            .map(|f| ArchiveWarning::new(run, f.code, f.detail))
            .collect();
        warnings.extend(data.record_archive_warnings(run));
        let overrides = (!warnings.is_empty()).then(|| {
            let mut o = evidence.unwrap_or_default();
            o.codes = warnings.iter().map(|w| w.code.clone()).collect();
            o.at_ms = crate::state::now_ms();
            o
        });
        (warnings, overrides)
    }

    /// After a verified Exit: close the run's pane once, then archive the run
    /// unless the owner must confirm an Archive warning. The pane close is saved before it is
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
                self.archive_after_exit(&id).await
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

    /// The archive step of a verified Exit. The exit already shows the process
    /// is gone, so only an unreported completion is confirmed here. A held
    /// ticket claim, open questions, approvals and uncertain input are not: the
    /// owner decides those, so the run stays exited with the reason shown.
    async fn archive_after_exit(&self, id: &str) -> Option<String> {
        let what = |w: &crate::lifecycle::ArchiveWarning| match w.code.as_str() {
            "open_question" => "open questions",
            "saved_answer" => "saved answers",
            "pending_approval" => "pending approvals",
            "uncertain_input" => "uncertain input",
            "map_claim" => "a held ticket claim",
            "unfinished" => "an unreported completion",
            _ => "a warning",
        };
        let mut acknowledged = Vec::new();
        // A warning can appear between two reads; a few passes settle it.
        for _ in 0..3 {
            match self.archive_run(id, &acknowledged).await {
                Err(error) => return Some(format!("{error:#}")),
                Ok(ArchiveOutcome::Archived(_)) => return None,
                Ok(ArchiveOutcome::NeedsAcknowledgement(warnings)) => {
                    let left: Vec<_> = warnings
                        .iter()
                        .filter(|w| w.code != "unfinished")
                        .map(what)
                        .collect();
                    if !left.is_empty() {
                        return Some(format!(
                            "Archive it yourself to confirm: {}",
                            left.join(", ")
                        ));
                    }
                    acknowledged = warnings.iter().map(|w| w.key.clone()).collect();
                }
            }
        }
        Some("Archive it yourself: the run kept changing while Drover archived it".into())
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

    pub(super) fn recheck_run_identity(store: &Store, run: &Run) -> Result<()> {
        let current = store
            .data
            .runs
            .iter()
            .find(|r| r.id == run.id)
            .context("unknown run")?;
        anyhow::ensure!(
            Self::same_identity(run, current),
            "Run identity changed during terminal absence check; refresh and reconcile first"
        );
        Ok(())
    }

    /// Whether two reads of a run describe the same process on the same host.
    fn same_identity(a: &Run, b: &Run) -> bool {
        a.status == b.status
            && a.pane_id == b.pane_id
            && a.terminal_id == b.terminal_id
            && a.agent_session == b.agent_session
            && a.host == b.host
            && a.spoke_id == b.spoke_id
            && a.herdr_session == b.herdr_session
            && a.herdr_target == b.herdr_target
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

    /// Archive or restore a workstream or project. Archive follows the same
    /// rules as [`Self::archive_run`] for every descendant, atomically: either
    /// every warning is confirmed and the whole scope is archived, or nothing
    /// changes. Restore restores only what this action archived.
    pub(super) async fn set_scope_archived_with(
        &self,
        scope: &crate::lifecycle::Scope,
        archived: bool,
        acknowledged: &[String],
    ) -> Result<ScopeOutcome> {
        let _guard = self.interactions.lock().await;
        let runs = {
            let mut store = self.store.lock().unwrap();
            // Repeated requests reconcile the recorded action without a fresh mutation.
            if store.data.scope_archive(scope)?.is_some() == archived {
                store.set_scope_archived(scope, archived, &[], &Default::default())?;
                return Ok(ScopeOutcome::Done);
            }
            store.data.scope_runs(scope)?
        };
        let mut findings: BTreeMap<String, Vec<Finding>> = BTreeMap::new();
        if archived {
            let mut snapshots = PaneSnapshots::default();
            for run in runs.iter().filter(|r| r.archived_ms.is_none()) {
                findings.insert(
                    run.id.clone(),
                    self.native_findings_in(run, &mut snapshots).await,
                );
            }
        }
        self.commit_scope_archive(scope, archived, acknowledged, runs, findings)
    }

    /// The locked half of a scope archive. `read` is each run as it was when
    /// its host findings were read; a run that differs now (pane rebound,
    /// status changed) or appeared is listed again, because what was read no
    /// longer describes it. Everything is judged on the runs as they are now.
    fn commit_scope_archive(
        &self,
        scope: &crate::lifecycle::Scope,
        archived: bool,
        acknowledged: &[String],
        read: Vec<Run>,
        mut findings: BTreeMap<String, Vec<Finding>>,
    ) -> Result<ScopeOutcome> {
        let read: BTreeMap<&str, &Run> = read.iter().map(|r| (r.id.as_str(), r)).collect();
        let mut store = self.store.lock().unwrap();
        let runs = store.data.scope_runs(scope)?;
        let mut warnings = Vec::new();
        let mut overrides = BTreeMap::new();
        if archived {
            for run in runs.iter().filter(|r| r.archived_ms.is_none()) {
                let unchanged = read
                    .get(run.id.as_str())
                    .is_some_and(|before| Self::same_identity(before, run));
                let native = match findings.remove(&run.id) {
                    Some(native) if unchanged => native,
                    _ => vec![Finding::new(
                        "host_unreachable",
                        "This run changed or appeared while Drover was reading the host, so its process was not checked.",
                    )],
                };
                let (run_warnings, mark) = self.collect_warnings(&store.data, run, native);
                if let Some(mark) = mark {
                    overrides.insert(run.id.clone(), mark);
                }
                warnings.extend(run_warnings);
            }
            if warnings.iter().any(|w| !acknowledged.contains(&w.key)) {
                return Ok(ScopeOutcome::NeedsAcknowledgement(warnings));
            }
        }
        store.set_scope_archived(scope, archived, &runs, &overrides)?;
        Ok(ScopeOutcome::Done)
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
                        blockers.push(crate::deletion::Blocker::run(run, anyhow::Error::new(live)));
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
        let ids = store.data.runs.iter().map(|r| r.id.clone()).collect();
        drop(store);
        self.client_versions.lock().unwrap().retain_runs(&ids);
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
