//! Durable auto-close decisions. Native input remains owned by run_controls.
use crate::run_controls::{Attempt, Capability, Identity, Outcome};
use crate::state::{Run, RunStatus, StateData};
use serde::{Deserialize, Serialize};

pub const GRACE_MS: u64 = 60_000;
pub const SOURCE_MAX_AGE_MS: u64 = 5_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TicketEvidence {
    pub map_id: String,
    pub ticket: u32,
    pub authority: crate::planning::DecisionAuthority,
    pub path: String,
    pub revision: String,
    pub content_hash: String,
    pub status: String,
    pub has_answer: bool,
    pub review_before_close: bool,
    pub observed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rule {
    pub name: String,
    pub passed: bool,
    pub reason: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Evaluation {
    pub rules: Vec<Rule>,
    pub activity_revision: String,
    pub ticket: Option<TicketEvidence>,
    pub identity: Option<Identity>,
    pub exit_method: Option<String>,
}
impl Evaluation {
    pub fn eligible(&self) -> bool {
        self.rules.iter().all(|rule| rule.passed)
    }
    pub fn reason(&self) -> String {
        self.rules
            .iter()
            .find(|rule| !rule.passed)
            .map(|rule| rule.reason.clone())
            .unwrap_or_else(|| "All auto-close rules passed".into())
    }
    pub fn same_context(&self, other: &Self) -> bool {
        let mut left = self.clone();
        let mut right = other.clone();
        for evaluation in [&mut left, &mut right] {
            if let Some(ticket) = &mut evaluation.ticket {
                ticket.observed_ms = 0;
            }
        }
        left == right
    }
}

/// Evidence comes from a new authoritative read, never the map cache alone.
/// `input_settling` is `Store::input_settling` for this run at `now`.
#[allow(clippy::too_many_arguments)]
pub fn evaluate(
    data: &StateData,
    run: &Run,
    enabled: bool,
    controls: &Capability,
    identity: Option<Identity>,
    source: Result<Option<TicketEvidence>, String>,
    input_settling: bool,
    now: u64,
) -> Evaluation {
    let mut rules = Vec::new();
    let mut rule = |name: &str, passed: bool, reason: &str| {
        rules.push(Rule {
            name: name.into(),
            passed,
            reason: reason.into(),
        })
    };
    rule(
        "opt_in",
        enabled,
        "Auto-close is off for this project/workstream",
    );
    rule(
        "active_scope",
        data.ensure_active_workstream(&run.workstream_id).is_ok() && run.archived_ms.is_none(),
        "The run or its parent scope is archived",
    );
    rule(
        "completion",
        run.completed_ms.is_some(),
        "Completion has not been reported",
    );
    rule(
        "live_run",
        run.status == RunStatus::Running && run.exited_ms.is_none(),
        "The agent is not a current running conversation",
    );
    rule(
        "source_link",
        run.source_request_id.is_none() || run.source_preview.is_some(),
        "The source launch identity is missing; a dispatched run cannot be treated as ticketless",
    );
    rule(
        "questions",
        !data
            .questions
            .iter()
            .any(|q| q.run_id == run.id && q.status.awaits_follow_up()),
        "A question or saved answer still needs follow-up",
    );
    rule(
        "native_approval",
        !run.pending_native_approval() && run.awaiting_owner.is_none(),
        "A native approval or owner dialog is pending",
    );
    rule(
        "input",
        !run.controls_unsettled() && run.uncertain_input_ids().is_empty() && !input_settling,
        "An input or control outcome is unresolved, or input is still being delivered",
    );
    rule(
        "waits",
        data.pending_waits(&run.id).next().is_none(),
        "The run is waiting to be woken",
    );
    let result_reason = match run.completion_outcome {
        Some(crate::state::CompletionOutcome::Blocked) => "The agent explicitly reports a blocker",
        Some(crate::state::CompletionOutcome::Failed) => "The agent explicitly reports a failure",
        Some(crate::state::CompletionOutcome::Succeeded) => "Success evidence does not match this active conversation; a fresh attestation is required",
        _ => "Successful completion has not been explicitly attested; legacy or unknown outcomes stay open",
    };
    rule(
        "completion_result",
        run.successfully_completed(),
        result_reason,
    );
    let document = run
        .source_preview
        .as_ref()
        .is_some_and(|p| matches!(p.source, crate::planning::RunSource::Document { .. }));
    rule(
        "document",
        !document,
        "Document runs remain open for owner instructions",
    );
    let dispatched = run
        .source_preview
        .as_ref()
        .is_some_and(|p| matches!(p.source, crate::planning::RunSource::Map { .. }));
    rule(
        "ephemeral_ticket_run",
        dispatched,
        "Auto-close applies only to agents launched from a map ticket, which answer one ticket per session",
    );
    rule(
        "follow_up_review",
        !data.artifact_data.attention.iter().any(|a| {
            a.run_id.as_deref() == Some(run.id.as_str()) && a.active && a.acknowledged_ms.is_none()
        }),
        "An artifact handoff or required owner review still needs follow-up",
    );
    let ticket = match source {
        Ok(evidence) => {
            rule(
                "source_available",
                !dispatched || evidence.is_some(),
                "The authoritative ticket could not be verified",
            );
            if let Some(ticket) = &evidence {
                rule(
                    "source_fresh",
                    now.saturating_sub(ticket.observed_ms) <= SOURCE_MAX_AGE_MS,
                    "The authoritative ticket evidence is stale",
                );
                rule(
                    "ticket_resolved",
                    ticket.status == "resolved",
                    "Ticket still open or claimed",
                );
                rule(
                    "ticket_answer",
                    ticket.has_answer && !ticket.content_hash.is_empty(),
                    "Resolved ticket has no verified Answer",
                );
                rule(
                    "ticket_review",
                    !ticket.review_before_close,
                    "Ticket requires review before closing",
                );
            }
            evidence
        }
        Err(_) => {
            rule(
                "source_available",
                false,
                "The authoritative ticket source is unavailable or changed",
            );
            None
        }
    };
    rule(
        "verified_exit",
        controls.enabled && identity.is_some(),
        &controls.reason,
    );
    let activity = serde_json::to_vec(&(
        run.completed_ms,
        run.reported_ms,
        run.completion_outcome,
        &run.completion_identity,
        run.control_actions
            .iter()
            .map(|a| {
                (
                    &a.request_id,
                    a.action,
                    a.outcome,
                    a.owner_confirmed_running_ms,
                    a.observed_absent_ms,
                )
            })
            .collect::<Vec<_>>(),
        data.questions
            .iter()
            .filter(|q| q.run_id == run.id)
            .map(|q| (&q.id, &q.status, q.asked_ms, q.answered_ms))
            .collect::<Vec<_>>(),
        data.artifact_data
            .attention
            .iter()
            .filter(|a| a.run_id.as_deref() == Some(run.id.as_str()))
            .map(|a| (&a.id, a.active, a.acknowledged_ms))
            .collect::<Vec<_>>(),
    ))
    .expect("Auto-close metadata is serializable");
    let activity_revision = crate::sha256_hex(&activity);
    Evaluation {
        activity_revision,
        rules,
        ticket,
        identity,
        exit_method: controls.method.clone(),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    NotClosed,
    Grace,
    KeptOpen,
    Closing,
    Closed,
    Uncertain,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Decision {
    pub at_ms: u64,
    pub phase: Phase,
    pub reason: String,
    pub evaluation: Option<Evaluation>,
    pub deadline_ms: Option<u64>,
    pub request_id: Option<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct State {
    pub phase: Phase,
    pub reason: String,
    pub keep_open: bool,
    pub started_ms: Option<u64>,
    pub deadline_ms: Option<u64>,
    pub request_id: Option<String>,
    pub evaluation: Option<Evaluation>,
    #[serde(default)]
    pub decisions: Vec<Decision>,
}
impl State {
    fn record(&mut self, now: u64) {
        self.decisions.push(Decision {
            at_ms: now,
            phase: self.phase.clone(),
            reason: self.reason.clone(),
            evaluation: self.evaluation.clone(),
            deadline_ms: self.deadline_ms,
            request_id: self.request_id.clone(),
        });
    }
    /// Called only after verified same-conversation Resume succeeds.
    pub fn resumed(&mut self, now: u64) {
        self.phase = if self.keep_open {
            Phase::KeptOpen
        } else {
            Phase::NotClosed
        };
        self.reason = if self.keep_open {
            "Owner kept this run open; Resume preserves that decision"
        } else {
            "Conversation resumed; fresh successful completion and a new full grace are required"
        }
        .into();
        self.started_ms = None;
        self.deadline_ms = None;
        self.request_id = None;
        self.evaluation = None;
        self.record(now);
    }
    /// The run was exited, so a pending grace has nothing left to close.
    pub fn cancel_for_exit(&mut self, now: u64) {
        if self.phase == Phase::Grace {
            self.phase = Phase::NotClosed;
            self.reason = "Auto-close grace cancelled: the agent exited".into();
            self.started_ms = None;
            self.deadline_ms = None;
            self.request_id = None;
            self.record(now);
        }
    }
    /// Returns true when durable state changed. Identical polling is inert.
    pub fn observe(&mut self, evaluation: Evaluation, now: u64) -> bool {
        if self.keep_open
            || self.request_id.is_some()
                && matches!(
                    self.phase,
                    Phase::Closing | Phase::Closed | Phase::Uncertain | Phase::NotClosed
                )
        {
            return false;
        }
        if self.phase == Phase::Grace
            && self
                .evaluation
                .as_ref()
                .is_some_and(|old| old.same_context(&evaluation))
        {
            return false;
        }
        if self.phase == Phase::NotClosed
            && self.reason == evaluation.reason()
            && self
                .evaluation
                .as_ref()
                .is_some_and(|old| old.same_context(&evaluation))
        {
            return false;
        }
        if self.phase == Phase::Grace {
            self.phase = Phase::NotClosed;
            self.reason =
                "Auto-close grace cancelled: eligibility, source or identity changed".into();
            self.deadline_ms = None;
            self.started_ms = None;
            self.request_id = None;
            self.evaluation = Some(evaluation);
            self.record(now);
            return true;
        }
        self.reason = evaluation.reason();
        self.evaluation = Some(evaluation.clone());
        if evaluation.eligible() {
            self.phase = Phase::Grace;
            self.started_ms = Some(now);
            self.deadline_ms = Some(now.saturating_add(GRACE_MS));
            self.request_id = Some(format!("auto_{}", crate::random_hex(12)));
            self.reason = "Eligible: closing after a 60-second grace unless kept open".into();
        } else {
            self.phase = Phase::NotClosed;
            self.started_ms = None;
            self.deadline_ms = None;
            self.request_id = None;
        }
        self.record(now);
        true
    }
    pub fn on_restart(&mut self, now: u64, has_input_intent: bool) -> bool {
        match self.phase {
            Phase::Grace => {
                self.phase = Phase::NotClosed;
                self.reason = "Grace cancelled by hub restart; fresh evidence and a full new grace are required".into();
                self.started_ms = None;
                self.deadline_ms = None;
                self.request_id = None;
                self.evaluation = None;
            }
            Phase::Closing if has_input_intent => {
                self.phase = Phase::Uncertain;
                self.reason = "Hub restarted during auto-close; reconcile the recorded exit without resending".into();
            }
            Phase::Closing => {
                self.phase = Phase::NotClosed;
                self.reason = "Hub restarted before any Exit input intent; fresh evidence and a new full grace are required".into();
                self.started_ms = None;
                self.deadline_ms = None;
                self.request_id = None;
                self.evaluation = None;
            }
            _ => return false,
        }
        self.record(now);
        true
    }
    pub fn keep_open(&mut self, expected_started_ms: u64, now: u64) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.phase == Phase::Grace && self.started_ms == Some(expected_started_ms),
            "Auto-close grace changed; refresh first"
        );
        self.keep_open = true;
        self.phase = Phase::KeptOpen;
        self.reason = "Kept open by the owner for this run".into();
        self.deadline_ms = None;
        self.record(now);
        Ok(())
    }
    pub fn begin_closing(
        &mut self,
        expected_started_ms: u64,
        fresh: &Evaluation,
        now: u64,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.keep_open
                && self.phase == Phase::Grace
                && self.started_ms == Some(expected_started_ms)
                && fresh.eligible()
                && self
                    .evaluation
                    .as_ref()
                    .is_some_and(|old| old.same_context(fresh)),
            "Auto-close eligibility, source, identity or grace changed"
        );
        self.phase = Phase::Closing;
        self.reason = "Rechecking all rules immediately before verified Exit".into();
        self.evaluation = Some(fresh.clone());
        self.record(now);
        Ok(())
    }
    pub fn refused_before_intent(&mut self, now: u64) {
        self.phase = Phase::NotClosed;
        self.reason = "Not closed: native Exit admission changed before input intent".into();
        self.record(now);
        self.request_id = None;
        self.started_ms = None;
        self.deadline_ms = None;
    }
    pub fn observe_attempt(&mut self, attempt: &Attempt, now: u64) -> bool {
        if self.request_id.as_deref() != Some(attempt.request_id.as_str()) {
            return false;
        }
        let (phase, reason) = match attempt.outcome {
            Outcome::Confirmed => (Phase::Closed, "Closed: native exit absence confirmed"),
            Outcome::NotSent => (
                Phase::NotClosed,
                "Not closed: verified Exit was refused before sending",
            ),
            Outcome::Sending | Outcome::Submitted => (
                Phase::Closing,
                "Exit requested; waiting for verified absence; no repeat will be sent",
            ),
            Outcome::Uncertain => (
                Phase::Uncertain,
                "Exit outcome uncertain; inspect and reconcile; nothing will be resent",
            ),
        };
        if self.phase == phase && self.reason == reason {
            return false;
        }
        self.phase = phase;
        self.reason = reason.into();
        self.record(now);
        if attempt.outcome == Outcome::NotSent {
            self.request_id = None;
            self.started_ms = None;
            self.deadline_ms = None;
        }
        true
    }
}

impl crate::state::Store {
    /// Keep state, decision history and ledger outbox atomic when persistence fails.
    pub(crate) fn set_auto_close(&mut self, id: &str, state: State) -> anyhow::Result<Run> {
        let previous = self.data.clone();
        let result = self.update_run(id, |run| run.auto_close = state);
        if result.is_err() {
            self.data = previous;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::QuestionStatus;
    fn eligible() -> Evaluation {
        Evaluation {
            activity_revision: "test".into(),
            rules: vec![Rule {
                name: "all".into(),
                passed: true,
                reason: "Passed".into(),
            }],
            ticket: None,
            identity: None,
            exit_method: Some("native /exit".into()),
        }
    }
    #[test]
    fn grace_changes_restart_and_keep_open_are_durable_without_poll_flood() {
        let mut state = State::default();
        let evaluation = eligible();
        assert!(state.observe(evaluation.clone(), 100));
        assert_eq!(state.deadline_ms, Some(60_100));
        assert!(!state.observe(evaluation.clone(), 101));
        assert_eq!(state.decisions.len(), 1);
        let mut changed = evaluation.clone();
        changed.rules[0].passed = false;
        assert!(state.observe(changed, 200));
        assert_eq!(state.phase, Phase::NotClosed);
        assert!(state.observe(evaluation.clone(), 300));
        assert_eq!(state.deadline_ms, Some(60_300));
        assert!(state.on_restart(400, false));
        assert_eq!(state.deadline_ms, None);
        assert!(state.observe(evaluation.clone(), 500));
        assert_eq!(state.deadline_ms, Some(60_500));
        state.keep_open(500, 510).unwrap();
        let mut restored: State =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        assert!(!restored.on_restart(600, false));
        assert!(!restored.observe(evaluation, 700));
        assert_eq!(restored.phase, Phase::KeptOpen);
    }
    fn fixture() -> (tempfile::TempDir, crate::state::Store, Run) {
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
        let project = store.create_project("Synthetic auto-close").unwrap();
        let ws = store.create_workstream(&project.id, "Fixture").unwrap();
        let run = store.create_run(&ws.id, "codex", "/tmp", "demo").unwrap();
        let run = store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.completed_ms = Some(10);
                r.reported_ms = Some(10);
                r.reported_status = Some("Completed synthetic fixture".into());
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("terminal".into());
                r.agent_session = Some("conversation".into());
                r.completion_outcome = Some(crate::state::CompletionOutcome::Succeeded);
                r.completion_identity = crate::state::CompletionIdentity::of(r);
            })
            .unwrap();
        // Auto-close applies only to map-ticket runs.
        let evidence = ticket();
        let preview = source_preview(
            &run,
            crate::planning::RunSource::Map {
                map_id: evidence.map_id.clone(),
                ticket: evidence.ticket,
                ticket_path: evidence.path.clone(),
                revision: evidence.revision.clone(),
                source: evidence.authority.registration.clone(),
                registration: Box::new(evidence.authority.registration.clone()),
            },
        );
        let run = store
            .update_run(&run.id, |r| r.source_preview = Some(preview.clone()))
            .unwrap();
        (dir, store, run)
    }
    #[test]
    fn a_build_commander_is_never_auto_closed() {
        let (_dir, mut store, run) = fixture();
        let preview = source_preview(
            &run,
            crate::planning::RunSource::Commander {
                map_id: ticket().map_id,
                revision: "map-revision".into(),
                source: ticket().authority.registration,
            },
        );
        let run = store
            .update_run(&run.id, |r| r.source_preview = Some(preview.clone()))
            .unwrap();
        let verdict = policy(&store.data, &run, true, Ok(None));
        assert!(!verdict.eligible());
    }
    fn capability() -> Capability {
        Capability {
            enabled: true,
            method: Some("Send /exit through the CLI's own prompt".into()),
            reason: "Synthetic policy fixture only".into(),
        }
    }
    fn policy(
        data: &StateData,
        run: &Run,
        enabled: bool,
        source: Result<Option<TicketEvidence>, String>,
    ) -> Evaluation {
        evaluate(
            data,
            run,
            enabled,
            &capability(),
            Some(Identity::of(run, "synthetic policy proof".into())),
            source,
            false,
            100_000,
        )
    }
    fn ticket() -> TicketEvidence {
        TicketEvidence {
            map_id: "map".into(),
            ticket: 1,
            authority: crate::planning::DecisionAuthority {
                registration: crate::planning::MapSource {
                    host: "local".into(),
                    checkout: "/tmp/checkout".into(),
                    path: "map.md".into(),
                    spoke_id: None,
                    herdr_session: "demo".into(),
                },
                registration_revision: 1,
                checkout: "/tmp/checkout".into(),
                location: "/tmp/checkout/map.md".into(),
            },
            path: "issues/01-fixture.md".into(),
            revision: "map-revision".into(),
            content_hash: "sha256:fixture".into(),
            status: "resolved".into(),
            has_answer: true,
            review_before_close: false,
            observed_ms: 100_000,
        }
    }
    fn source_preview(
        run: &Run,
        source: crate::planning::RunSource,
    ) -> crate::planning::SourcePreview {
        let request = match &source {
            crate::planning::RunSource::Map { map_id, ticket, .. } => {
                crate::planning::SourceRequest::Map {
                    map_id: map_id.clone(),
                    ticket: *ticket,
                }
            }
            crate::planning::RunSource::Document { attachment_id, .. } => {
                crate::planning::SourceRequest::Document {
                    attachment_id: attachment_id.clone(),
                }
            }
            crate::planning::RunSource::Commander { map_id, .. } => {
                crate::planning::SourceRequest::Commander {
                    map_id: map_id.clone(),
                }
            }
        };
        crate::planning::SourcePreview {
            request,
            options: Default::default(),
            source,
            settings: crate::workflow::EffectiveLaunch {
                agent_kind: Default::default(),
                workstream_id: run.workstream_id.clone(),
                workflow_id: String::new(),
                workflow_revision: 0,
                workflow_name: "Synthetic".into(),
                host: "local".into(),
                cwd: "/tmp".into(),
                cli: "codex".into(),
                model: None,
                instructions: String::new(),
                prompt: String::new(),
                final_prompt: String::new(),
            },
            execution_spoke_id: None,
            execution_session: Some("demo".into()),
        }
    }
    #[test]
    fn auto_close_verified_resume_preserves_history_and_keep_open_requires_new_grace() {
        for prior_phase in [Phase::Grace, Phase::Closed, Phase::Uncertain] {
            for keep_open in [false, true] {
                let mut state = State::default();
                state.observe(eligible(), 10);
                let old = state.decisions.clone();
                state.phase = prior_phase.clone();
                state.request_id = Some("old-exit".into());
                state.keep_open = keep_open;
                state.resumed(20);
                assert_eq!(state.keep_open, keep_open);
                assert_eq!(state.decisions[..old.len()], old);
                assert!(state.request_id.is_none());
                assert!(state.started_ms.is_none());
                assert!(state.deadline_ms.is_none());
                if keep_open {
                    assert_eq!(state.phase, Phase::KeptOpen);
                    assert!(!state.observe(eligible(), 30));
                } else {
                    assert_eq!(state.phase, Phase::NotClosed);
                    assert!(state.observe(eligible(), 30));
                    assert_eq!(state.deadline_ms, Some(30 + GRACE_MS));
                }
            }
        }
    }

    #[test]
    fn auto_close_requires_explicit_current_success_not_legacy_prose() {
        use crate::state::{CompletionIdentity, CompletionOutcome};
        let (dir, mut store, run) = fixture();
        for message in [
            "The task failed: required tests are red",
            "Implementation finished; required tests failed",
            "All done",
        ] {
            let legacy = store.report_completion(&run.id, message, true).unwrap();
            assert!(!policy(&store.data, &legacy, true, Ok(Some(ticket()))).eligible());
            assert!(policy(&store.data, &legacy, true, Ok(Some(ticket())))
                .reason()
                .contains("explicitly attested"));
        }
        for outcome in [
            CompletionOutcome::Blocked,
            CompletionOutcome::Failed,
            CompletionOutcome::Unknown,
        ] {
            let reported = store
                .report_completion_outcome(
                    &run.id,
                    "Implementation finished; required tests failed",
                    true,
                    Some(outcome),
                )
                .unwrap();
            assert!(reported.completion_needs_attention());
            assert!(!policy(&store.data, &reported, true, Ok(Some(ticket()))).eligible());
        }
        let success = store
            .report_completion_outcome(
                &run.id,
                "All required checks passed",
                true,
                Some(CompletionOutcome::Succeeded),
            )
            .unwrap();
        assert!(success.successfully_completed());
        assert!(!success.completion_needs_attention());
        assert!(policy(&store.data, &success, true, Ok(Some(ticket()))).eligible());
        let before = store.data.clone();
        let failed_save = dir.path().join("state.json.tmp");
        std::fs::create_dir(&failed_save).unwrap();
        assert!(store
            .report_completion_outcome(
                &run.id,
                "Save failure",
                true,
                Some(CompletionOutcome::Failed)
            )
            .is_err());
        assert_eq!(
            store.data, before,
            "failed report save rolls back outcome and its identity together"
        );
        std::fs::remove_dir(failed_save).unwrap();
        let restored = crate::state::Store::open(dir.path().join("state.json")).unwrap();
        assert!(restored.data.runs[0].successfully_completed());
        let mut replacement = success.clone();
        replacement.agent_session = Some("replacement conversation".into());
        assert_ne!(
            replacement.completion_identity,
            CompletionIdentity::of(&replacement)
        );
        assert!(!policy(&store.data, &replacement, true, Ok(Some(ticket()))).eligible());
        assert!(replacement.completion_needs_attention());
        let progress = store
            .report_completion_outcome(
                &run.id,
                "Starting another required check",
                false,
                Some(CompletionOutcome::Succeeded),
            )
            .unwrap();
        assert!(progress.completed_ms.is_none());
        assert!(progress.completion_outcome.is_none());
        assert!(progress.completion_identity.is_none());
        assert!(!policy(&store.data, &progress, true, Ok(Some(ticket()))).eligible());
        let legacy_json = serde_json::to_value(&run).unwrap();
        let mut legacy_json = legacy_json.as_object().unwrap().clone();
        legacy_json.remove("completion_outcome");
        legacy_json.remove("completion_identity");
        let legacy: Run = serde_json::from_value(legacy_json.into()).unwrap();
        assert!(!legacy.successfully_completed());
    }

    #[test]
    fn policy_blocks_follow_up_failures_documents_reviews_and_unverified_native_cells() {
        let (_dir, mut store, run) = fixture();
        assert!(policy(&store.data, &run, true, Ok(Some(ticket()))).eligible());
        assert!(policy(&store.data, &run, false, Ok(Some(ticket())))
            .reason()
            .contains("off"));
        let mut missing_source = run.clone();
        missing_source.source_request_id = Some("old-map-dispatch".into());
        missing_source.source_preview = None;
        assert!(
            policy(&store.data, &missing_source, true, Ok(Some(ticket())))
                .reason()
                .contains("source launch identity")
        );
        let mut incomplete = run.clone();
        incomplete.completed_ms = None;
        assert!(!policy(&store.data, &incomplete, true, Ok(Some(ticket()))).eligible());
        let question = store
            .ask_question(&run.id, "PRIVATE QUESTION BODY", &[])
            .unwrap();
        let waiting = policy(&store.data, &run, true, Ok(Some(ticket())));
        assert!(waiting.reason().contains("question"));
        store
            .answer_question(&question.id, "PRIVATE ANSWER BODY")
            .unwrap();
        assert!(policy(&store.data, &run, true, Ok(Some(ticket())))
            .reason()
            .contains("saved answer"));
        store.data.questions[0].status = QuestionStatus::Delivered;
        assert!(policy(&store.data, &run, true, Ok(Some(ticket()))).eligible());
        let mut approval = run.clone();
        approval.native_approval_pending = true;
        assert!(policy(&store.data, &approval, true, Ok(Some(ticket())))
            .reason()
            .contains("native approval"));
        let mut failed = run.clone();
        failed.reported_status = Some("Implementation finished; required tests are red".into());
        failed.completion_outcome = Some(crate::state::CompletionOutcome::Blocked);
        assert!(policy(&store.data, &failed, true, Ok(Some(ticket())))
            .reason()
            .contains("blocker"));
        let mut document = run.clone();
        document.source_preview = Some(source_preview(
            &run,
            crate::planning::RunSource::Document {
                artifact_id: "doc".into(),
                attachment_id: "attachment".into(),
                attachment_revision: 1,
                reference: crate::planning::DocumentReference::Url {
                    url: "https://example.test/fixture".into(),
                },
            },
        ));
        assert!(policy(&store.data, &document, true, Ok(Some(ticket())))
            .reason()
            .contains("Document"));
        store
            .data
            .artifact_data
            .attention
            .push(crate::artifacts::ArtifactAttention {
                provider_watch_id: None,
                id: "review".into(),
                artifact_id: "pr".into(),
                project_id: "project".into(),
                workstream_id: Some(run.workstream_id.clone()),
                run_id: Some(run.id.clone()),
                kind: "handoff".into(),
                source_key: "fixture".into(),
                created_ms: 1,
                active: true,
                acknowledged_ms: None,
                stale: false,
            });
        assert!(policy(&store.data, &run, true, Ok(Some(ticket())))
            .reason()
            .contains("review"));
        store.data.artifact_data.attention[0].acknowledged_ms = Some(2);
        let unverified = Capability {
            enabled: false,
            method: None,
            reason: "Native method is not live-verified on this host".into(),
        };
        assert!(!evaluate(
            &store.data,
            &run,
            true,
            &unverified,
            None,
            Ok(Some(ticket())),
            false,
            100_000
        )
        .eligible());
    }
    #[test]
    fn input_still_settling_fails_the_input_rule_until_it_settles() {
        use crate::state::{DeliveryState, InputOutcome, DELIVERY_SETTLE_MS};
        let (_dir, mut store, run) = fixture();
        let other = store
            .create_run(&run.workstream_id, "codex", "/tmp", "other")
            .unwrap();
        // The same store predicate the daemon passes to evaluate.
        let held = |store: &crate::state::Store, run: &Run| {
            evaluate(
                &store.data,
                run,
                true,
                &capability(),
                Some(Identity::of(run, "synthetic policy proof".into())),
                Ok(Some(ticket())),
                store.input_settling(&run.id, 100_000),
                100_000,
            )
        };
        assert!(held(&store, &run).eligible());
        store
            .enqueue_owner_prompt(&run.id, "req-1", "follow up")
            .unwrap();
        // Queued prompts are not typed yet; the pane is untouched.
        store.data.deliveries[0].state = DeliveryState::Submitted;
        store.data.deliveries[0].updated_ms = 99_000;
        let blocked = held(&store, &run);
        assert!(!blocked.eligible());
        assert!(
            blocked.reason().contains("input is still being delivered"),
            "{}",
            blocked.reason()
        );
        store.data.deliveries[0].state = DeliveryState::Delivered;
        store.data.deliveries[0].updated_ms = 100_000 - 1_000;
        assert!(!held(&store, &run).eligible());
        store.data.deliveries[0].updated_ms = 100_000 - DELIVERY_SETTLE_MS;
        assert!(held(&store, &run).eligible());
        // A saved-answer wake typed a moment ago holds it too.
        let question = store.ask_question(&run.id, "Which?", &[]).unwrap();
        store
            .set_wake_outcome_at(&question.id, InputOutcome::Submitted, 99_000)
            .unwrap();
        store.data.questions[0].status = QuestionStatus::Delivered;
        assert!(!held(&store, &run).eligible());
        store
            .set_wake_outcome_at(
                &question.id,
                InputOutcome::Submitted,
                100_000 - DELIVERY_SETTLE_MS,
            )
            .unwrap();
        assert!(held(&store, &run).eligible());
        store
            .set_wake_outcome_at(&question.id, InputOutcome::Submitted, 99_000)
            .unwrap();
        let unrelated = held(&store, &other);
        assert!(
            unrelated
                .rules
                .iter()
                .find(|r| r.name == "input")
                .unwrap()
                .passed,
            "an unrelated run is unaffected"
        );
    }
    #[test]
    fn a_submitted_prompt_holds_the_input_rule_only_until_the_observation_bound() {
        use crate::state::{DeliveryState, DELIVERY_OBSERVE_MS};
        let (_dir, mut store, run) = fixture();
        store
            .enqueue_owner_prompt(&run.id, "req-1", "follow up")
            .unwrap();
        store.data.deliveries[0].state = DeliveryState::Submitted;
        store.data.deliveries[0].updated_ms = 100_000;
        let at = |now: u64| {
            evaluate(
                &store.data,
                &run,
                true,
                &capability(),
                Some(Identity::of(&run, "synthetic policy proof".into())),
                Ok(Some(TicketEvidence {
                    observed_ms: now,
                    ..ticket()
                })),
                store.input_settling(&run.id, now),
                now,
            )
        };
        for now in [100_000, 100_000 + DELIVERY_OBSERVE_MS - 100] {
            assert!(!at(now).eligible(), "held at {now}");
        }
        for now in [
            100_000 + DELIVERY_OBSERVE_MS,
            100_000 + 10 * DELIVERY_OBSERVE_MS,
        ] {
            let decision = at(now);
            assert!(
                decision
                    .rules
                    .iter()
                    .find(|r| r.name == "input")
                    .unwrap()
                    .passed,
                "input rule passes at {now}"
            );
        }
    }
    #[test]
    fn a_wake_still_sending_with_no_fresh_marker_alone_holds_the_input_rule() {
        let (_dir, mut store, run) = fixture();
        let question = store.ask_question(&run.id, "Which?", &[]).unwrap();
        // Only the outcome: no marker was stamped, no owner prompt exists.
        store.data.questions[0].wake_outcome = Some(crate::state::InputOutcome::Sending);
        store.data.questions[0].status = QuestionStatus::Delivered;
        assert_eq!(store.wake_marker(&run.id), None);
        assert_eq!(store.data.questions[0].id, question.id);
        let held = |store: &crate::state::Store, now: u64| {
            evaluate(
                &store.data,
                &run,
                true,
                &capability(),
                Some(Identity::of(&run, "synthetic policy proof".into())),
                Ok(Some(TicketEvidence {
                    observed_ms: now,
                    ..ticket()
                })),
                store.input_settling(&run.id, now),
                now,
            )
        };
        for now in [100_000, 100_000 + 10 * crate::state::DELIVERY_SETTLE_MS] {
            let blocked = held(&store, now);
            let failed: Vec<_> = blocked
                .rules
                .iter()
                .filter(|r| !r.passed)
                .map(|r| r.name.as_str())
                .collect();
            assert_eq!(failed, ["input"], "only the input rule fails at {now}");
        }
        store.data.questions[0].wake_outcome = Some(crate::state::InputOutcome::Submitted);
        assert!(held(&store, 100_000).eligible(), "no marker, not sending");
    }
    #[test]
    fn only_map_ticket_runs_are_ephemeral_enough_to_auto_close() {
        let (_dir, store, run) = fixture();
        assert!(policy(&store.data, &run, true, Ok(Some(ticket()))).eligible());
        let mut ticketless = run.clone();
        ticketless.source_preview = None;
        let refused = policy(&store.data, &ticketless, true, Ok(None));
        assert!(!refused.eligible());
        assert!(
            refused.reason().contains("one ticket per session"),
            "{}",
            refused.reason()
        );
    }
    #[test]
    fn source_freshness_answer_review_and_context_changes_cancel_the_grace() {
        let (_dir, store, mut run) = fixture();
        let evidence = ticket();
        run.source_preview = Some(source_preview(
            &run,
            crate::planning::RunSource::Map {
                map_id: evidence.map_id.clone(),
                ticket: evidence.ticket,
                ticket_path: evidence.path.clone(),
                revision: evidence.revision.clone(),
                source: evidence.authority.registration.clone(),
                registration: Box::new(evidence.authority.registration.clone()),
            },
        ));
        let accepted = policy(&store.data, &run, true, Ok(Some(evidence.clone())));
        assert!(accepted.eligible());
        assert!(!policy(&store.data, &run, true, Ok(None)).eligible());
        assert!(!policy(&store.data, &run, true, Err("source unavailable".into())).eligible());
        for (status, answer, review, age) in [
            ("open", true, false, 0),
            ("claimed", true, false, 0),
            ("resolved", false, false, 0),
            ("resolved", true, true, 0),
            ("resolved", true, false, 6_000),
        ] {
            let mut changed = evidence.clone();
            changed.status = status.into();
            changed.has_answer = answer;
            changed.review_before_close = review;
            changed.observed_ms -= age;
            assert!(!policy(&store.data, &run, true, Ok(Some(changed))).eligible());
        }
        let mut state = State::default();
        state.observe(accepted.clone(), 100);
        let mut reread = accepted.clone();
        reread.ticket.as_mut().unwrap().observed_ms += 1;
        assert!(
            !state.observe(reread, 200),
            "A fresh identical read does not reset the timer"
        );
        let mut changed = accepted.clone();
        changed.ticket.as_mut().unwrap().content_hash = "sha256:changed".into();
        assert!(state.observe(changed.clone(), 300));
        assert_eq!(state.phase, Phase::NotClosed);
        assert!(state.observe(changed, 400));
        assert_eq!(state.deadline_ms, Some(60_400));
        assert!(
            state.begin_closing(100, &accepted, 500).is_err(),
            "Stale confirmation cannot close a newer grace"
        );
        let mut replacement = accepted;
        replacement.identity.as_mut().unwrap().terminal_id = Some("replacement".into());
        assert!(state.observe(replacement, 600));
        assert_eq!(state.phase, Phase::NotClosed);
    }
    #[test]
    fn a_new_even_delivered_question_restarts_grace_and_private_bodies_never_enter_evidence() {
        let (_dir, mut store, run) = fixture();
        let before = policy(&store.data, &run, true, Ok(Some(ticket())));
        let mut state = State::default();
        state.observe(before.clone(), 100);
        let q = store
            .ask_question(&run.id, "PRIVATE QUESTION BODY", &[])
            .unwrap();
        store.answer_question(&q.id, "PRIVATE ANSWER BODY").unwrap();
        store.data.questions[0].status = QuestionStatus::Delivered;
        let fresh = policy(&store.data, &run, true, Ok(Some(ticket())));
        assert!(fresh.eligible());
        assert!(!before.same_context(&fresh));
        assert!(state.observe(fresh.clone(), 200));
        assert_eq!(state.phase, Phase::NotClosed);
        state.observe(fresh, 300);
        assert_eq!(state.deadline_ms, Some(60_300));
        let encoded = serde_json::to_string(&state).unwrap();
        assert!(!encoded.contains("PRIVATE"));
    }
    #[test]
    fn failed_save_does_not_keep_open_and_restart_cancels_full_grace_before_any_input() {
        let (dir, mut store, run) = fixture();
        let mut state = State::default();
        state.observe(eligible(), 100);
        store.set_auto_close(&run.id, state).unwrap();
        let before = store.data.clone();
        let mut kept = store.data.runs[0].auto_close.clone();
        kept.keep_open(100, 200).unwrap();
        std::fs::create_dir(dir.path().join("state.json.tmp")).unwrap();
        assert!(store.set_auto_close(&run.id, kept).is_err());
        assert_eq!(store.data, before);
        std::fs::remove_dir(dir.path().join("state.json.tmp")).unwrap();
        drop(store);
        let mut reopened = crate::state::Store::open(dir.path().join("state.json")).unwrap();
        assert_eq!(reopened.data.runs[0].auto_close.phase, Phase::NotClosed);
        assert_eq!(reopened.data.runs[0].auto_close.deadline_ms, None);
        assert!(reopened.data.runs[0].control_actions.is_empty());
        let mut fresh = reopened.data.runs[0].auto_close.clone();
        fresh.observe(eligible(), 300);
        assert_eq!(fresh.deadline_ms, Some(60_300));
        fresh.keep_open(300, 400).unwrap();
        reopened.set_auto_close(&run.id, fresh).unwrap();
        drop(reopened);
        let kept = crate::state::Store::open(dir.path().join("state.json")).unwrap();
        assert!(kept.data.runs[0].auto_close.keep_open);
        assert_eq!(kept.data.runs[0].auto_close.phase, Phase::KeptOpen);
    }
    #[test]
    fn decision_history_is_scoped_private_body_free_and_unchanged_polling_is_inert() {
        let (_dir, mut store, run) = fixture();
        let question = store
            .ask_question(&run.id, "PRIVATE QUESTION", &[])
            .unwrap();
        store
            .answer_question(&question.id, "PRIVATE ANSWER")
            .unwrap();
        store.data.questions[0].status = QuestionStatus::Delivered;
        let before = store.data.clone();
        let evaluation = policy(&store.data, &run, true, Ok(Some(ticket())));
        let mut state = State::default();
        state.observe(evaluation.clone(), 100);
        for now in 101..201 {
            assert!(!state.observe(evaluation.clone(), now));
        }
        assert_eq!(state.decisions.len(), 1);
        let summary = serde_json::to_value(Summary::from(&state)).unwrap();
        assert!(
            summary.get("decisions").is_none(),
            "Polling does not copy full decision history"
        );
        store.data.runs[0].auto_close = state;
        let events = crate::ledger::changes(&before, &store.data);
        let decisions: Vec<_> = events.iter().filter(|e| e.kind == "auto_close").collect();
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].run_id.as_deref(), Some(run.id.as_str()));
        assert!(decisions[0]
            .auto_close
            .as_ref()
            .unwrap()
            .evaluation
            .is_some());
        assert!(!serde_json::to_string(&decisions)
            .unwrap()
            .contains("PRIVATE"));
    }
    #[test]
    fn known_not_sent_or_restart_before_intent_allows_only_a_new_full_grace() {
        let (_dir, _store, run) = fixture();
        let evaluation = eligible();
        let mut state = State::default();
        state.observe(evaluation.clone(), 100);
        state.begin_closing(100, &evaluation, 200).unwrap();
        let old_request = state.request_id.clone().unwrap();
        let refused = Attempt {
            request_id: old_request.clone(),
            action: crate::run_controls::Action::Exit,
            identity: Identity::of(&run, "synthetic".into()),
            method: "native /exit".into(),
            outcome: Outcome::NotSent,
            at_ms: 200,
            detail: "Refused before input".into(),
            owner_confirmed_running_ms: None,
            observed_absent_ms: None,
        };
        assert!(state.observe_attempt(&refused, 300));
        assert!(state.request_id.is_none());
        assert_eq!(
            state.decisions.last().unwrap().request_id.as_deref(),
            Some(old_request.as_str())
        );
        assert!(state.observe(evaluation.clone(), 400));
        assert_eq!(state.deadline_ms, Some(60_400));
        assert_ne!(state.request_id.as_deref(), Some(old_request.as_str()));
        state.begin_closing(400, &evaluation, 500).unwrap();
        assert!(state.on_restart(600, false));
        assert_eq!(state.phase, Phase::NotClosed);
        assert!(state.request_id.is_none());
        state.observe(evaluation, 700);
        assert_eq!(state.deadline_ms, Some(60_700));
    }
    #[test]
    fn lost_exit_reply_and_restart_never_prepare_another_automatic_input() {
        let (_dir, _store, run) = fixture();
        let evaluation = eligible();
        let mut state = State::default();
        state.observe(evaluation.clone(), 100);
        state.begin_closing(100, &evaluation, 200).unwrap();
        let attempt = Attempt {
            request_id: state.request_id.clone().unwrap(),
            action: crate::run_controls::Action::Exit,
            identity: Identity::of(&run, "synthetic".into()),
            method: "native /exit".into(),
            outcome: Outcome::Uncertain,
            at_ms: 200,
            detail: "Reply lost".into(),
            owner_confirmed_running_ms: None,
            observed_absent_ms: None,
        };
        assert!(state.observe_attempt(&attempt, 300));
        assert_eq!(state.phase, Phase::Uncertain);
        assert!(!state.observe(evaluation.clone(), 400));
        assert!(!state.on_restart(500, true));
        assert!(!state.observe(evaluation, 600));
        assert_eq!(
            state.request_id.as_deref(),
            Some(attempt.request_id.as_str())
        );
        let mut observed = attempt;
        observed.outcome = Outcome::Confirmed;
        assert!(state.observe_attempt(&observed, 700));
        assert_eq!(state.phase, Phase::Closed);
        let count = state.decisions.len();
        assert!(!state.observe_attempt(&observed, 800));
        assert_eq!(state.decisions.len(), count);
    }
}

/// Compact polling record; full rule/source/decision evidence stays on explicit controls reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Summary {
    pub phase: Phase,
    pub reason: String,
    pub keep_open: bool,
    pub started_ms: Option<u64>,
    pub deadline_ms: Option<u64>,
    pub exit_method: Option<String>,
    pub decision_count: usize,
}
impl From<&State> for Summary {
    fn from(state: &State) -> Self {
        Self {
            phase: state.phase.clone(),
            reason: state.reason.clone(),
            keep_open: state.keep_open,
            started_ms: state.started_ms,
            deadline_ms: state.deadline_ms,
            exit_method: state
                .evaluation
                .as_ref()
                .and_then(|e| e.exit_method.clone()),
            decision_count: state.decisions.len(),
        }
    }
}
