//! Decides whether a run still owns the live pane Drover last saw it in.
//! A pane ID alone locates; it never identifies. Actions on a run are allowed
//! only when the live pane still matches what the run recorded.

use crate::herdr::Pane;
use crate::state::{Run, RunStatus};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VerificationState {
    /// The live pane matches the run: controls are available.
    Verified,
    /// The recorded conversation is gone. Its terminal may still hold a shell.
    Gone,
    /// The pane ID exists but holds a different terminal or agent session.
    Reused,
    /// Not enough evidence to tie the run to the live pane.
    Unverified,
    /// The Herdr session could not be read, so nothing was checked.
    Unchecked,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Verification {
    pub state: VerificationState,
    pub reason: String,
    /// The recorded terminal is absent rather than holding an exited shell.
    #[serde(default)]
    pub terminal_absent: bool,
    /// Actions the owner may take on this run right now.
    pub controls: Vec<String>,
    /// The pane can be shown in Herdr. True when the pane, terminal and CLI match,
    /// even if the conversation inside changed: showing a pane sends no input.
    #[serde(default)]
    pub focusable: bool,
    /// The pane, terminal and CLI match but the conversation id differs. The
    /// one fact [`cleared_conversation`] may act on.
    #[serde(default)]
    pub conversation_changed: bool,
}

fn v(state: VerificationState, reason: &str) -> Verification {
    Verification {
        state,
        reason: reason.into(),
        terminal_absent: false,
        controls: Vec::new(),
        focusable: false,
        conversation_changed: false,
    }
}

pub fn verify(run: &Run, panes: &[Pane], server_session: &str) -> Verification {
    use VerificationState::*;
    // A launch held up by a CLI dialog can still be opened to answer it.
    let waiting = run.status == RunStatus::Launching && run.awaiting_owner.is_some();
    let instance = matching_instance(run, panes, server_session);
    if run.status != RunStatus::Running && !waiting {
        return match instance {
            Err(absence) if absence.state == Gone => absence,
            _ => v(Unverified, "the run is not running"),
        };
    }
    match instance {
        Err(_)
            if run.exited_ms.is_some()
                && cli_absent_in_recorded_terminal(run, panes, server_session) =>
        {
            v(
                Gone,
                "the recorded CLI exited; its same terminal now holds a shell",
            )
        }
        Err(why) => why,
        Ok(_) => Verification {
            state: Verified,
            reason: "the pane matches the recorded server, terminal and agent".into(),
            terminal_absent: false,
            controls: vec!["focus".into()],
            focusable: true,
            conversation_changed: false,
        },
    }
}

/// What a pane holds now: pane, terminal and conversation. The live conversation
/// counts even when the run recorded none, or has since adopted it.
pub fn pane_identity(pane_id: Option<&str>, panes: &[Pane]) -> String {
    let live = panes.iter().find(|p| Some(p.pane_id.as_str()) == pane_id);
    serde_json::json!([
        pane_id,
        live.and_then(|p| p.terminal_id.as_deref()),
        live.and_then(|p| p.agent_session.as_deref()),
    ])
    .to_string()
}

/// A shell observation is bound to the recorded execution endpoint and terminal,
/// and never substitutes for missing or replaced conversation identity.
pub fn cli_absent_in_recorded_terminal(run: &Run, panes: &[Pane], session: &str) -> bool {
    run.status == RunStatus::Running
        && run.herdr_session == session
        && run.herdr_target.as_ref() == Some(&crate::herdr::HerdrTarget::tui(session))
        && run.agent_session.is_some()
        && run.terminal_id.is_some()
        && panes.iter().any(|p| {
            Some(&p.pane_id) == run.pane_id.as_ref()
                && p.terminal_id == run.terminal_id
                && p.agent.is_none()
        })
}

/// A start Herdr refused before input leaves an idle shell in the recorded
/// terminal. True only when that exact pane and terminal still show no agent.
pub fn idle_shell_in_recorded_terminal(run: &Run, panes: &[Pane], session: &str) -> bool {
    run.status == RunStatus::Failed
        && run.start_refused_before_input
        && run.herdr_session == session
        && run.herdr_target.as_ref() == Some(&crate::herdr::HerdrTarget::tui(session))
        && run.terminal_id.is_some()
        && panes.iter().any(|p| {
            Some(&p.pane_id) == run.pane_id.as_ref()
                && p.terminal_id == run.terminal_id
                && p.agent.is_none()
        })
}

/// Instance identity is independent of readiness. A launched CLI may report
/// through MCP before Herdr's readiness wait finishes; that does not grant UI controls.
pub fn matching_instance<'a>(
    run: &Run,
    panes: &'a [Pane],
    server_session: &str,
) -> Result<&'a Pane, Verification> {
    use VerificationState::*;
    if run.herdr_target.as_ref() != Some(&crate::herdr::HerdrTarget::tui(server_session)) {
        return Err(v(
            Unverified,
            "the run target is missing, unsupported or differs from the execution endpoint",
        ));
    }
    if run.herdr_session != server_session {
        return Err(v(
            Unverified,
            "the run belongs to a different Herdr server session",
        ));
    }
    let Some(terminal) = run.terminal_id.as_deref() else {
        return Err(v(Unverified, "no terminal was recorded for this run"));
    };
    let Some(live) = panes
        .iter()
        .find(|p| Some(&p.pane_id) == run.pane_id.as_ref())
    else {
        if panes
            .iter()
            .any(|pane| pane.terminal_id.as_deref() == Some(terminal))
        {
            return Err(v(
                Unverified,
                "Herdr now reports this terminal under a different pane ID",
            ));
        }
        return Err(Verification {
            terminal_absent: true,
            ..v(
                Gone,
                "the recorded terminal is absent from the Herdr snapshot",
            )
        });
    };
    match &live.terminal_id {
        None => return Err(v(Unverified, "Herdr did not report the pane's terminal")),
        Some(t) if t != terminal => {
            return Err(v(Reused, "the pane now holds a different terminal"));
        }
        _ => {}
    }
    if live.agent.as_deref() != Some(run.cli.as_str()) {
        return Err(v(Unverified, "the pane no longer runs this agent CLI"));
    }
    if let Some(expected) = &run.agent_session {
        match &live.agent_session {
            Some(s) if s == expected => {}
            Some(_) => {
                return Err(Verification {
                    focusable: true,
                    conversation_changed: true,
                    ..v(Reused, "the pane now holds a different agent session")
                })
            }
            None => return Err(v(Unverified, "Herdr no longer reports the agent session")),
        }
    }
    Ok(live)
}

/// A Herdr restart renumbers terminals. The recorded terminal is gone from the
/// snapshot and the same pane now runs the same CLI in the same folder, with a
/// conversation to adopt: the owner's work carries on there, so it is handled like
/// a cleared conversation. A terminal that still exists elsewhere is not this case.
fn continues_after_terminal_loss(run: &Run, panes: &[Pane]) -> bool {
    let Some(recorded) = run.terminal_id.as_deref() else {
        return false;
    };
    panes
        .iter()
        .find(|p| Some(&p.pane_id) == run.pane_id.as_ref())
        .is_some_and(|live| {
            live.terminal_id.as_deref().is_some_and(|t| t != recorded)
                && live.agent.as_deref() == Some(run.cli.as_str())
                && live.agent_session.is_some()
                && live.agent_session != run.agent_session
                && live.cwd.as_deref() == Some(run.cwd.as_str())
        })
        && !panes
            .iter()
            .any(|p| p.terminal_id.as_deref() == Some(recorded))
}

/// The live pane when a launched or adopted Claude Code run still owns its
/// recorded pane, terminal and CLI on this host but the pane now reports a new
/// conversation (the owner ran `/clear`). Any other mismatch, another CLI, a
/// remote host, an exited or archived run is `None` and keeps its present reason.
pub fn cleared_conversation<'a>(
    run: &Run,
    panes: &'a [Pane],
    server_session: &str,
) -> Option<&'a Pane> {
    if run.host != crate::state::LOCAL_HOST
        || run.cli != "claude"
        || run.status != RunStatus::Running
        || run.exited_ms.is_some()
        || run.archived_ms.is_some()
        // A restored run that was already replaced is history, not a candidate.
        || run.replaced_by.is_some()
    {
        return None;
    }
    let changed = matching_instance(run, panes, server_session)
        .err()
        .is_some_and(|why| why.conversation_changed)
        || continues_after_terminal_loss(run, panes);
    changed
        .then(|| {
            panes
                .iter()
                .find(|p| Some(&p.pane_id) == run.pane_id.as_ref())
        })
        .flatten()
}

/// Whether an exited local Claude Code run's own conversation is running again in
/// its recorded pane and terminal: the owner resumed it outside Drover.
pub fn returned_conversation(run: &Run, panes: &[Pane], server_session: &str) -> bool {
    run.host == crate::state::LOCAL_HOST
        && run.cli == "claude"
        && run.status == RunStatus::Running
        && run.exited_ms.is_some()
        && run.archived_ms.is_none()
        && run.replaced_by.is_none()
        && run.agent_session.is_some()
        && matching_instance(run, panes, server_session).is_ok()
}

/// The live pane when Herdr restored a running run's pane under a new terminal
/// ID (a Herdr restart renumbers terminals): the same pane, CLI and conversation,
/// only the terminal differs. The conversation ID is the identity that survives
/// the restart, so the run keeps its pane and takes the new terminal.
pub fn restored_terminal<'a>(
    run: &Run,
    panes: &'a [Pane],
    server_session: &str,
) -> Option<&'a Pane> {
    // A lost control or input was sent to the old terminal; a new one cannot settle it.
    if run.controls_unsettled() || !run.unacknowledged_input_ids().is_empty() {
        return None;
    }
    if run.host != crate::state::LOCAL_HOST
        || run.status != RunStatus::Running
        || run.exited_ms.is_some()
        || run.archived_ms.is_some()
        || run.herdr_session != server_session
        || run.herdr_target.as_ref() != Some(&crate::herdr::HerdrTarget::tui(server_session))
    {
        return None;
    }
    let expected = run.agent_session.as_ref()?;
    let live = panes
        .iter()
        .find(|p| Some(&p.pane_id) == run.pane_id.as_ref())?;
    (live.terminal_id.is_some()
        && live.terminal_id != run.terminal_id
        && live.agent.as_deref() == Some(run.cli.as_str())
        && live.agent_session.as_ref() == Some(expected))
    .then_some(live)
}

pub fn unchecked(why: &str) -> Verification {
    v(VerificationState::Unchecked, why)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Edit = Box<dyn Fn(&mut Pane)>;

    fn run() -> Run {
        Run {
            native_session: None,
            exit_closure: None,
            reopened_ms: None,
            predecessor_run_id: None,
            continuations: Vec::new(),
            completion_outcome: None,
            ticket_gate: None,
            completion_identity: None,
            auto_close: Default::default(),
            native_approval_pending: false,
            exited_approval_dismissed_ms: None,
            archive_cascade: None,
            replaced_by: None,
            replaces: None,
            control_actions: Vec::new(),
            exited_ms: None,
            archived_ms: None,
            completed_ms: None,
            no_herdr_launch_attempt: false,
            start_refused_before_input: false,
            claim_abandoned: false,
            tab_label: None,
            resume_tab_label: None,
            agent_kind: Default::default(),
            kind_number: 1,
            custom_name: None,
            herdr_target: Some(crate::herdr::HerdrTarget::tui("s")),
            source_request_id: None,
            source_stage: None,
            source_preview: None,
            workflow_request_id: None,
            launch_prompt_outcome: None,
            delivery_acknowledgements: Default::default(),
            attention_since_ms: None,
            launch: None,
            id: "run_1".into(),
            workstream_id: "ws".into(),
            cli: "claude".into(),
            cwd: "/".into(),
            status: RunStatus::Running,
            detail: String::new(),
            herdr_session: "s".into(),
            pane_id: Some("w1:p1".into()),
            terminal_id: Some("term_a".into()),
            created_ms: 0,
            adopted: true,
            agent_session: Some("sess".into()),
            reported_status: None,
            reported_ms: None,
            awaiting_owner: None,
            trust_decision: None,
            host: "local".into(),
            spoke_id: None,
        }
    }

    fn pane() -> Pane {
        Pane {
            pane_id: "w1:p1".into(),
            workspace_id: None,
            tab_id: None,
            terminal_id: Some("term_a".into()),
            focused: false,
            agent_status: None,
            agent: Some("claude".into()),
            agent_session: Some("sess".into()),
            cwd: None,
            state_change_seq: None,
            completion_seq: None,
        }
    }

    #[test]
    fn identical_pane_and_conversation_ids_from_another_server_are_unverified() {
        let verification = verify(&run(), &[pane()], "different-server");
        assert_eq!(verification.state, VerificationState::Unverified);
        assert!(verification.controls.is_empty());
        assert!(matching_instance(&run(), &[pane()], "different-server").is_err());
        let mut starting = run();
        starting.status = RunStatus::Launching;
        starting.awaiting_owner = None;
        assert!(matching_instance(&starting, &[pane()], "s").is_ok());
        assert!(verify(&starting, &[pane()], "s").controls.is_empty());
    }

    #[test]
    fn only_a_local_runs_terminal_is_followed_after_a_restart() {
        let mut restored = pane();
        restored.terminal_id = Some("term_restored".into());
        let mut local = run();
        local.host = crate::state::LOCAL_HOST.into();
        local.agent_session = Some("sess".into());
        let panes = [restored];
        assert!(restored_terminal(&local, &panes, "s").is_some());
        let mut remote = local.clone();
        remote.host = "linux".into();
        assert!(
            restored_terminal(&remote, &panes, "s").is_none(),
            "a remote cell's replaced target never receives a prompt"
        );
    }

    #[test]
    fn matching_pane_is_verified_with_controls() {
        let r = verify(&run(), &[pane()], "s");
        assert_eq!(r.state, VerificationState::Verified);
        assert_eq!(r.controls, vec!["focus"]);
    }

    #[test]
    fn a_changed_conversation_in_the_same_pane_and_terminal_can_be_focused_but_nothing_else() {
        let mut cleared = pane();
        cleared.agent_session = Some("new-conversation".into());
        let r = verify(&run(), &[cleared.clone()], "s");
        assert_eq!(r.state, VerificationState::Reused);
        assert!(r.focusable, "showing a pane sends no input");
        assert!(
            r.controls.is_empty(),
            "no control may act on a new conversation"
        );
        // A different terminal, a different CLI or a missing pane is never focusable.
        let mut other_terminal = cleared.clone();
        other_terminal.terminal_id = Some("term_b".into());
        assert!(!verify(&run(), &[other_terminal], "s").focusable);
        let mut other_cli = cleared;
        other_cli.agent = Some("codex".into());
        assert!(!verify(&run(), &[other_cli], "s").focusable);
        assert!(!verify(&run(), &[], "s").focusable);
    }

    #[test]
    fn a_terminal_moved_to_another_workspace_is_not_verified_absent() {
        let mut moved = pane();
        moved.pane_id = "w2:p7".into();
        let result = matching_instance(&run(), &[moved], "s").unwrap_err();
        assert_eq!(result.state, VerificationState::Unverified, "{result:?}");
        assert!(result.controls.is_empty());
    }

    #[test]
    fn every_mismatch_withholds_controls() {
        let cases: Vec<(Edit, VerificationState)> = vec![
            (
                Box::new(|p| p.terminal_id = Some("term_b".into())),
                VerificationState::Reused,
            ),
            (
                Box::new(|p| p.agent_session = Some("other".into())),
                VerificationState::Reused,
            ),
            (
                Box::new(|p| p.agent_session = None),
                VerificationState::Unverified,
            ),
            (
                Box::new(|p| p.terminal_id = None),
                VerificationState::Unverified,
            ),
            (Box::new(|p| p.agent = None), VerificationState::Unverified),
            (
                Box::new(|p| p.agent = Some("codex".into())),
                VerificationState::Unverified,
            ),
        ];
        for (edit, want) in cases {
            let mut p = pane();
            edit(&mut p);
            let r = verify(&run(), &[p], "s");
            assert_eq!(r.state, want, "{}", r.reason);
            assert!(r.controls.is_empty());
        }
        assert_eq!(verify(&run(), &[], "s").state, VerificationState::Gone);
        let mut stopped = run();
        stopped.status = RunStatus::Unknown;
        assert_eq!(
            verify(&stopped, &[pane()], "s").state,
            VerificationState::Unverified
        );
        let mut no_term = run();
        no_term.terminal_id = None;
        assert_eq!(
            verify(&no_term, &[pane()], "s").state,
            VerificationState::Unverified
        );
    }
    #[test]
    fn matching_panes_never_authorize_missing_core_or_redirected_targets() {
        use crate::herdr::{HerdrBackend, HerdrTarget};
        let original = run();
        let mut targets = vec![None];
        for field in ["backend", "session", "socket", "machine"] {
            let mut target = HerdrTarget::tui("s");
            match field {
                "backend" => target.backend = HerdrBackend::Core,
                "session" => target.session = "another".into(),
                "socket" => target.socket = Some("/another/socket".into()),
                _ => target.machine = Some("another-machine".into()),
            }
            targets.push(Some(target));
        }
        for target in targets {
            let mut candidate = original.clone();
            candidate.herdr_target = target;
            let result = verify(&candidate, &[pane()], "s");
            assert_eq!(result.state, VerificationState::Unverified);
            assert!(result.controls.is_empty());
        }
    }
}
