use crate::daemon::test_support::{hub, PromptRig, UnprovenControls};
use crate::daemon::*;

#[tokio::test]
async fn shared_native_observation_records_natural_exit_without_controls_and_refuses_unknowns() {
    use crate::run_controls::{Action, Attempt, Identity, Outcome};
    for boundary in ["view", "background"] {
        for mode in [
            "same-shell",
            "gone",
            "reused",
            "another-agent",
            "unknown-session",
            "unavailable",
            "changed-target",
            "missing-pin",
            "save-failure",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let h = hub(dir.path());
            let run = {
                let mut store = h.store.lock().unwrap();
                let project = store.create_project("P").unwrap();
                let workstream = store.create_workstream(&project.id, "W").unwrap();
                let run = store
                    .create_run(&workstream.id, "claude", "/tmp", "none")
                    .unwrap();
                store
                    .update_run(&run.id, |r| {
                        r.status = RunStatus::Running;
                        r.pane_id = Some("w1:p1".into());
                        r.terminal_id = Some("original".into());
                        r.agent_session = Some("native".into());
                        r.native_approval_pending = true;
                        r.completed_ms = Some(1);
                        r.source_request_id = Some("retained-claim".into());
                        if mode == "missing-pin" {
                            r.agent_session = None;
                        }
                        r.control_actions.push(Attempt {
                            request_id: "uncertain-exit".into(),
                            action: Action::Exit,
                            identity: Identity::of(r, "unverified".into()),
                            method: "/exit".into(),
                            outcome: Outcome::Uncertain,
                            at_ms: 1,
                            detail: "Unknown delivery".into(),
                            owner_confirmed_running_ms: None,
                            observed_absent_ms: None,
                        });
                    })
                    .unwrap();
                store
                    .ask_question(&run.id, "Retained question?", &[])
                    .unwrap();
                if mode == "changed-target" {
                    store.data.local_herdr_target = Some(crate::herdr::HerdrTarget::tui("other"));
                }
                store.data.runs[0].clone()
            };
            let mut pane: Pane = serde_json::from_value(serde_json::json!({"pane_id":"w1:p1","terminal_id":"original","agent_status":"unknown","focused":false})).unwrap();
            if mode == "reused" {
                pane.terminal_id = Some("replacement".into());
            }
            if mode == "another-agent" {
                pane.agent = Some("codex".into());
            }
            if mode == "unknown-session" {
                pane.agent = Some("claude".into());
            }
            let panes = if mode == "unavailable" {
                Err(HerdrError {
                    kind: "unavailable".into(),
                    message: "offline".into(),
                })
            } else {
                Ok(if mode == "gone" {
                    Vec::new()
                } else {
                    vec![pane]
                })
            };
            if mode == "save-failure" {
                std::fs::remove_file(dir.path().join("state.json")).unwrap();
                std::fs::create_dir(dir.path().join("state.json")).unwrap();
            }
            h.absences.with_gap_ms(0);
            if boundary == "background" {
                // One absent snapshot is only pending; the second confirms.
                h.record_attention_observation(LOCAL_HOST, &panes);
                h.record_attention_observation(LOCAL_HOST, &panes);
            } else {
                // Read-only GETs never record an exit, however often they repeat.
                let _ = h.view(run.clone(), &panes).await;
                let _ = h.view(run.clone(), &panes).await;
            }
            let stored = h.recorded_run(&run.id).unwrap();
            let exited = boundary == "background" && matches!(mode, "same-shell" | "gone");
            assert_eq!(stored.exited_ms.is_some(), exited, "{boundary}/{mode}");
            assert_eq!(
                stored.control_actions[0].outcome == Outcome::Confirmed,
                exited,
                "{boundary}/{mode}"
            );
            assert!(
                stored.native_approval_pending,
                "Disappearance/unknown cannot answer a native request"
            );
            assert_eq!(stored.source_request_id.as_deref(), Some("retained-claim"));
            assert_eq!(
                h.store.lock().unwrap().data.questions[0].status,
                QuestionStatus::Waiting
            );
            if exited {
                let summary: crate::run_list::RunSummary =
                    h.view(stored.clone(), &panes).await.into();
                assert_eq!(
                    summary.verification.state,
                    crate::verify::VerificationState::Gone
                );
                assert_eq!(summary.exited_ms, stored.exited_ms);
            }
        }
    }
}

#[tokio::test]
async fn exit_waits_for_the_whole_delivery_window_and_interrupt_only_while_typing() {
    let _controls = UnprovenControls::enabled();
    let rig = PromptRig::new("working");
    rig.send("req-1", "first").await.unwrap();
    rig.status("idle");
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    let held = "A prompt is being delivered";
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(
        controls.exit.reason.contains(held),
        "{}",
        controls.exit.reason
    );
    assert!(
        controls.interrupt.enabled,
        "Esc after Enter stops the turn just started: {}",
        controls.interrupt.reason
    );
    rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Submitting;
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    for capability in [&controls.exit, &controls.interrupt] {
        assert!(!capability.enabled);
        assert!(capability.reason.contains(held), "{}", capability.reason);
    }
    // Delivered under the settle window still holds Exit; past it the hold ends.
    {
        let mut store = rig.hub.store.lock().unwrap();
        let record = &mut store.data.deliveries[0];
        record.state = DeliveryState::Delivered;
        record.updated_ms = crate::state::now_ms();
    }
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(controls.exit.reason.contains(held));
    assert!(controls.interrupt.enabled, "{}", controls.interrupt.reason);
    rig.hub.store.lock().unwrap().data.deliveries[0].updated_ms =
        crate::state::now_ms() - crate::state::DELIVERY_SETTLE_MS - 1;
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(
        !controls.exit.reason.contains(held),
        "{}",
        controls.exit.reason
    );
}

#[tokio::test]
async fn exit_stops_waiting_on_a_submitted_prompt_after_the_observation_bound() {
    let _controls = UnprovenControls::enabled();
    let held = "A prompt is being delivered";
    let rig = PromptRig::new("idle");
    rig.send("req-1", "first").await.unwrap();
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    let age = |ms: u64| {
        rig.hub.store.lock().unwrap().data.deliveries[0].updated_ms =
            crate::state::now_ms().saturating_sub(ms);
    };
    age(crate::state::DELIVERY_OBSERVE_MS - 5_000);
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(
        controls.exit.reason.contains(held),
        "{}",
        controls.exit.reason
    );
    age(crate::state::DELIVERY_OBSERVE_MS + 1_000);
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(
        !controls.exit.reason.contains(held),
        "{}",
        controls.exit.reason
    );
    assert!(controls.interrupt.enabled, "{}", controls.interrupt.reason);
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
}

#[tokio::test]
async fn a_delivery_hold_replaces_only_a_control_that_would_otherwise_be_enabled() {
    let held = "A prompt is being delivered";
    let _controls = UnprovenControls::enabled();
    let rig = PromptRig::new("idle");
    // Nothing in flight: the control is the real (enabled) one.
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(controls.exit.enabled, "{}", controls.exit.reason);
    rig.send("req-1", "first").await.unwrap();
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(!controls.exit.enabled);
    assert!(
        controls.exit.reason.contains(held),
        "{}",
        controls.exit.reason
    );
    // An exited run keeps its real reason during a delivery.
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&rig.run, |r| r.exited_ms = Some(1))
        .unwrap();
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    for capability in [&controls.exit, &controls.interrupt] {
        assert!(
            capability.reason.contains("Agent exited"),
            "{}",
            capability.reason
        );
    }
    // An archived run refuses Interrupt; Exit alone reaches it, with the same proofs.
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&rig.run, |r| {
            r.exited_ms = None;
            r.archived_ms = Some(1);
        })
        .unwrap();
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(controls
        .interrupt
        .reason
        .contains("Restore this archived run"));
    assert!(
        !controls.exit.reason.contains("Restore this archived run"),
        "{}",
        controls.exit.reason
    );
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&rig.run, |r| {
            r.archived_ms = None;
            r.host = "elsewhere".into();
        })
        .unwrap();
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(
        controls.exit.reason.contains("Remote CLI control"),
        "{}",
        controls.exit.reason
    );
}

/// An idle rig run that reported success, with auto-close on for its project.
fn auto_close_rig() -> PromptRig {
    let rig = PromptRig::new("idle");
    {
        let mut store = rig.hub.store.lock().unwrap();
        store
            .report_completion_outcome(
                &rig.run,
                "done",
                true,
                Some(crate::state::CompletionOutcome::Succeeded),
            )
            .unwrap();
    }
    let project = {
        let store = rig.hub.store.lock().unwrap();
        store.data.projects[0].id.clone()
    };
    let mut settings = rig.hub.settings.lock().unwrap();
    let view = settings.view();
    let mut config = view.stored;
    config.project_auto_close.insert(project, true);
    settings.save(view.revision, config).unwrap();
    drop(settings);
    rig
}

#[tokio::test]
async fn a_typed_wake_holds_exit_for_the_window_and_interrupt_only_while_it_is_sending() {
    use crate::state::InputOutcome;
    let _controls = UnprovenControls::enabled();
    let rig = PromptRig::new("idle");
    let question = rig
        .hub
        .store
        .lock()
        .unwrap()
        .ask_question(&rig.run, "Which?", &[])
        .unwrap()
        .id;
    let held = "saved answer is being delivered";
    // Sending: input is being typed, so both wait.
    rig.hub
        .store
        .lock()
        .unwrap()
        .set_wake_outcome(&question, InputOutcome::Sending)
        .unwrap();
    let view = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(view.exit.reason.contains(held), "{}", view.exit.reason);
    assert!(
        view.interrupt.reason.contains(held),
        "{}",
        view.interrupt.reason
    );
    // Submitted and DeliveryUnknown (a send that errored may have typed):
    // Exit waits out the window, Interrupt is free.
    for outcome in [InputOutcome::Submitted, InputOutcome::DeliveryUnknown] {
        rig.hub
            .store
            .lock()
            .unwrap()
            .set_wake_outcome(&question, outcome)
            .unwrap();
        let view = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert!(!view.exit.enabled, "{outcome:?}");
        assert!(view.exit.reason.contains(held), "{}", view.exit.reason);
        assert!(
            view.interrupt.enabled,
            "{outcome:?}: {}",
            view.interrupt.reason
        );
    }
    rig.hub
        .store
        .lock()
        .unwrap()
        .backdate_wake_marker(&rig.run, crate::state::DELIVERY_SETTLE_MS);
    let view = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(view.exit.enabled, "{}", view.exit.reason);
    assert!(view.interrupt.enabled);
}

#[tokio::test]
async fn the_request_path_refuses_exit_while_input_is_in_flight() {
    use crate::run_controls::Action;
    let _controls = UnprovenControls::enabled();
    let rig = PromptRig::new("idle");
    let identity = rig
        .hub
        .run_controls_locked(&rig.run)
        .await
        .unwrap()
        .identity;
    rig.send("req-1", "first").await.unwrap();
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    let refused = rig
        .hub
        .control_run(&rig.run, "exit-1", Action::Exit, identity.clone())
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("A prompt is being delivered"),
        "{refused}"
    );
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    assert!(run.control_actions.is_empty(), "no intent was recorded");
    assert_eq!(rig.sends().len(), 1, "only the owner prompt was typed");
    // A typed saved-answer wake holds it for the same reason.
    rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Delivered;
    rig.settle();
    {
        let mut store = rig.hub.store.lock().unwrap();
        let q = store.ask_question(&rig.run, "Which?", &[]).unwrap();
        store
            .set_wake_outcome(&q.id, crate::state::InputOutcome::Submitted)
            .unwrap();
    }
    let refused = rig
        .hub
        .control_run(&rig.run, "exit-2", Action::Exit, identity.clone())
        .await
        .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("saved answer is being delivered"),
        "{refused}"
    );
    assert!(rig
        .hub
        .recorded_run(&rig.run)
        .unwrap()
        .control_actions
        .is_empty());
    // Once everything has settled the request is admitted past the hold
    // (it is then refused for want of a native process proof, with an
    // intent recorded: the contrast that proves the hold did the refusing).
    rig.hub
        .store
        .lock()
        .unwrap()
        .backdate_wake_marker(&rig.run, crate::state::DELIVERY_SETTLE_MS);
    rig.hub
        .control_run(&rig.run, "exit-3", Action::Exit, identity)
        .await
        .unwrap();
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    assert_eq!(run.control_actions.len(), 1);
    assert_eq!(rig.sends().len(), 1, "nothing typed without a native proof");
}

#[tokio::test]
async fn the_request_path_refuses_interrupt_only_while_input_is_being_typed() {
    use crate::run_controls::Action;
    use crate::state::InputOutcome;
    let _controls = UnprovenControls::enabled();
    let rig = PromptRig::new("idle");
    let identity = rig
        .hub
        .run_controls_locked(&rig.run)
        .await
        .unwrap()
        .identity;
    rig.send("req-1", "first").await.unwrap();
    let intents = || {
        rig.hub
            .recorded_run(&rig.run)
            .unwrap()
            .control_actions
            .len()
    };
    let interrupt = |request: &'static str| {
        let identity = identity.clone();
        let rig = &rig;
        async move {
            rig.hub
                .control_run(&rig.run, request, Action::Interrupt, identity)
                .await
        }
    };
    // Submitting: the text is being typed, so Interrupt and Exit are refused.
    rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Submitting;
    let error = interrupt("int-1").await.unwrap_err();
    assert!(
        error.to_string().contains("A prompt is being delivered"),
        "{error}"
    );
    assert_eq!(intents(), 0, "no intent was recorded");
    let error = rig
        .hub
        .control_run(&rig.run, "exit-1", Action::Exit, identity.clone())
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("A prompt is being delivered"),
        "{error}"
    );
    // A wake in Sending is the same.
    rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Delivered;
    rig.settle();
    let question = {
        let mut store = rig.hub.store.lock().unwrap();
        let q = store.ask_question(&rig.run, "Which?", &[]).unwrap();
        store
            .set_wake_outcome(&q.id, InputOutcome::Sending)
            .unwrap();
        q.id
    };
    let error = interrupt("int-2").await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("saved answer is being delivered"),
        "{error}"
    );
    assert_eq!(intents(), 0);
    // Submitted (owner prompt or wake): Esc is how the owner stops the turn.
    rig.hub
        .store
        .lock()
        .unwrap()
        .set_wake_outcome(&question, InputOutcome::Submitted)
        .unwrap();
    rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Submitted;
    interrupt("int-3").await.unwrap();
    assert_eq!(intents(), 1, "Interrupt was admitted while Submitted");
    // While Exit is still held for the window.
    let error = rig
        .hub
        .control_run(&rig.run, "exit-2", Action::Exit, identity)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("is being delivered"), "{error}");
}

#[tokio::test]
async fn auto_close_execute_refuses_while_input_is_in_flight() {
    use crate::auto_close::Phase;
    let _controls = UnprovenControls::enabled();
    let rig = auto_close_rig();
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    let mut evaluation = rig
        .hub
        .auto_close_evaluation(&rig.run, Ok(None), Some(&controls))
        .unwrap();
    // This rig's run is ticketless; the test is about in-flight input, so admit it
    // past the map-ticket rule and leave every other rule as evaluated.
    for rule in &mut evaluation.rules {
        if rule.name == "ephemeral_ticket_run" {
            rule.passed = true;
        }
    }
    assert!(evaluation.eligible(), "{}", evaluation.reason());
    let started = {
        let mut store = rig.hub.store.lock().unwrap();
        let mut state = store.data.runs[0].auto_close.clone();
        state.observe(evaluation, crate::state::now_ms());
        assert_eq!(state.phase, Phase::Grace);
        let started = state.started_ms.unwrap();
        store.set_auto_close(&rig.run, state).unwrap();
        started
    };
    // A prompt is submitted after the grace began.
    rig.send("req-1", "first").await.unwrap();
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    let refused = rig
        .hub
        .auto_close_execute(&rig.run, started)
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("Auto-close eligibility"),
        "the evaluation itself fails the input rule: {refused}"
    );
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    assert_ne!(run.auto_close.phase, Phase::Closing);
    let recorded = run.auto_close.evaluation.as_ref().unwrap();
    for name in ["input", "verified_exit"] {
        let rule = recorded.rules.iter().find(|r| r.name == name).unwrap();
        assert!(!rule.passed, "{name} is held while the prompt is in flight");
    }
    assert!(run.control_actions.is_empty());
    assert_eq!(rig.sends().len(), 1, "no /exit was typed");
}

#[tokio::test]
async fn exit_and_auto_close_wait_while_claude_s_input_box_holds_a_draft() {
    use crate::auto_close::Phase;
    let _controls = UnprovenControls::enabled();
    let rig = auto_close_rig();
    rig.claude_box("❯\u{a0}");
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(controls.exit.enabled, "{}", controls.exit.reason);
    let mut evaluation = rig
        .hub
        .auto_close_evaluation(&rig.run, Ok(None), Some(&controls))
        .unwrap();
    // As above: the rig's run is ticketless.
    for rule in &mut evaluation.rules {
        if rule.name == "ephemeral_ticket_run" {
            rule.passed = true;
        }
    }
    let started = {
        let mut store = rig.hub.store.lock().unwrap();
        let mut state = store.data.runs[0].auto_close.clone();
        state.observe(evaluation, crate::state::now_ms());
        assert_eq!(state.phase, Phase::Grace);
        let started = state.started_ms.unwrap();
        store.set_auto_close(&rig.run, state).unwrap();
        started
    };
    // The owner starts typing after the grace began.
    rig.claude_box("❯\u{a0}draft words");
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(!controls.exit.enabled);
    assert_eq!(controls.exit.reason, crate::herdr::DRAFT_WAIT);
    rig.hub
        .auto_close_execute(&rig.run, started)
        .await
        .unwrap_err();
    assert_ne!(
        rig.hub.recorded_run(&rig.run).unwrap().auto_close.phase,
        Phase::Closing
    );
    assert!(rig.sends().is_empty(), "no /exit was typed");
}

fn unverified_claude() -> crate::run_controls::ClientInfo {
    crate::run_controls::ClientInfo {
        name: "claude-code".into(),
        version: "3.0.1".into(),
    }
}

/// An unverified client's hello is remembered only to word the reason: Exit
/// stays off, no input is sent and no process proof appears.
#[tokio::test]
async fn an_unverified_hello_rewrites_the_reason_and_enables_nothing() {
    let _controls = UnprovenControls::enabled();
    let rig = PromptRig::new("idle");
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    let before = rig.hub.run_controls(&rig.run).await.unwrap();
    assert!(
        before.exit.enabled,
        "with the test seam and no report, the only refusal is the missing proof"
    );
    rig.hub.note_unverified_client(&run, &unverified_claude());
    let view = rig.hub.run_controls(&rig.run).await.unwrap();
    assert!(!view.exit.enabled && !view.interrupt.enabled);
    assert!(
        view.exit.reason.contains("reported version 3.0.1")
            && view.exit.reason.contains("2.x")
            && view.exit.reason.contains("Archive"),
        "{}",
        view.exit.reason
    );
    assert!(
        !view.interrupt.reason.contains("Exit is off"),
        "{}",
        view.interrupt.reason
    );
    assert!(
        view.identity.process.is_none(),
        "no process proof was bound"
    );
    assert!(rig.hub.control_proof(&run).is_none());
    assert!(rig.sends().is_empty(), "nothing was typed");
}

/// The unverified path takes neither the interaction lock nor any host read.
#[tokio::test]
async fn noting_an_unverified_client_takes_no_interaction_lock() {
    let rig = PromptRig::new("idle");
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    let held = rig.hub.interactions.lock().await;
    rig.hub.note_unverified_client(&run, &unverified_claude());
    drop(held);
    assert!(rig
        .hub
        .client_versions
        .lock()
        .unwrap()
        .unverified(&run)
        .is_some());
}

/// The remembered version is pruned with its run, and forgotten when the run
/// is no longer in the pane, terminal and conversation that reported it.
#[tokio::test]
async fn an_unverified_entry_is_pruned_with_its_run_and_does_not_outlive_its_pane() {
    let rig = PromptRig::new("idle");
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    rig.hub.note_unverified_client(&run, &unverified_claude());
    let mut replaced = run.clone();
    replaced.terminal_id = Some("another-terminal".into());
    {
        let mut versions = rig.hub.client_versions.lock().unwrap();
        assert!(versions.unverified(&run).is_some());
        assert!(
            versions.unverified(&replaced).is_none(),
            "a replaced terminal does not keep an old version"
        );
    }
    rig.hub
        .client_versions
        .lock()
        .unwrap()
        .retain_runs(&std::collections::HashSet::new());
    assert!(
        rig.hub
            .client_versions
            .lock()
            .unwrap()
            .unverified(&run)
            .is_none(),
        "a deleted run's entry is dropped"
    );
}

/// A hello can arrive before the run's pane and terminal are recorded: the
/// entry then binds to them when they appear, and a later replacement drops it.
#[tokio::test]
async fn a_hello_before_the_pane_is_recorded_still_words_the_reason_later() {
    let rig = PromptRig::new("idle");
    let mut early = rig.hub.recorded_run(&rig.run).unwrap();
    let recorded = early.clone();
    early.pane_id = None;
    early.terminal_id = None;
    rig.hub.note_unverified_client(&early, &unverified_claude());
    let mut versions = rig.hub.client_versions.lock().unwrap();
    assert!(
        versions.unverified(&early).is_some(),
        "still unbound while the run has no pane"
    );
    assert!(
        versions.unverified(&recorded).is_some(),
        "the reason appears once the pane is recorded"
    );
    let mut replaced = recorded.clone();
    replaced.pane_id = Some("w9:p9".into());
    assert!(
        versions.unverified(&replaced).is_none(),
        "it bound to the recorded pane, so a different one drops it"
    );
    assert!(
        versions.unverified(&recorded).is_none(),
        "and it stays dropped"
    );
}

/// Starts `read` against a Herdr that answers `snapshot` only once the run has
/// been rebound to terminal `t1`, so the rebind lands during the host read.
async fn rebound_during_read<T: Send + 'static, F>(
    rig: PromptRig,
    snapshot: &str,
    read: impl FnOnce(Arc<Hub>, String) -> F,
) -> T
where
    F: std::future::Future<Output = T> + Send + 'static,
{
    let dir = rig.dir.path().to_path_buf();
    let (started, release) = (dir.join("started"), dir.join("release"));
    let bin = dir.join("slow-herdr");
    crate::write_script(
        &bin,
        &format!(
            "#!/bin/sh\ntouch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.02; done\nprintf '%s\\n' '{snapshot}'\n",
            started.display(),
            release.display()
        ),
    );
    let mut hub = rig.hub;
    let run = rig.run.clone();
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");

    let reading = tokio::spawn(read(hub.clone(), run.clone()));
    tokio::time::timeout(Duration::from_secs(30), async {
        while !started.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    hub.store
        .lock()
        .unwrap()
        .update_run(&run, |r| r.terminal_id = Some("t1".into()))
        .unwrap();
    std::fs::write(&release, "").unwrap();
    reading.await.unwrap()
}

#[tokio::test]
async fn a_run_rebound_during_a_host_read_is_read_again() {
    let rig = PromptRig::new("idle");
    let controls = rebound_during_read(rig, r#"{"panes":[]}"#, |hub, run| async move {
        hub.run_controls(&run).await
    })
    .await;

    assert_eq!(
        controls.unwrap().identity.terminal_id.as_deref(),
        Some("t1")
    );
}

#[tokio::test]
async fn a_view_of_a_run_rebound_during_its_host_read_reads_again() {
    let rig = PromptRig::new("idle");
    let snapshot = r#"{"panes":[{"pane_id":"p0","terminal_id":"t1","agent":"claude","agent_session":"s0","agent_status":"idle"}]}"#;
    let detail = rebound_during_read(rig, snapshot, |hub, run_id| async move {
        hub.handle(Request::RunDetailV1 { run_id }).await
    })
    .await;

    let Response::RunView { run: view, .. } = detail else {
        panic!("expected a run view");
    };
    assert_eq!(
        view.verification.state,
        crate::verify::VerificationState::Verified,
        "{}",
        view.verification.reason
    );
    assert_eq!(view.run.terminal_id.as_deref(), Some("t1"));
    let send = view.send_control.unwrap();
    assert!(send.enabled, "{}", send.reason);
}

#[tokio::test]
async fn owner_prompts_of_a_run_rebound_during_its_host_read_reads_again() {
    let rig = PromptRig::new("idle");
    let snapshot = r#"{"panes":[{"pane_id":"p0","terminal_id":"t1","agent":"claude","agent_session":"s0","agent_status":"idle"}]}"#;
    let prompts = rebound_during_read(rig, snapshot, |hub, run_id| async move {
        hub.handle(Request::OwnerPrompts { run_id }).await
    })
    .await;

    let Response::OwnerPrompts { send, .. } = prompts else {
        panic!("expected owner prompts");
    };
    assert!(send.enabled, "{}", send.reason);
}

#[tokio::test]
async fn a_prompt_claude_puts_back_is_cleared_with_one_ctrl_c() {
    let rig = PromptRig::new("idle");
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    let identity = crate::run_controls::Identity::of(&run, "2.1.358 (Claude Code)".into());
    let rule = "─".repeat(20);
    for (input, may_clear, verified, ctrl_c) in [
        (Some("❯\u{a0}"), true, true, 0),
        (Some("❯\u{a0}A draft"), false, false, 0),
        (None, true, false, 0),
        (Some("❯\u{a0}Write a story"), true, true, 1),
    ] {
        let screen = input.map_or("a menu".into(), |input| {
            format!("{rule}\n{input}\n{rule}\n")
        });
        std::fs::write(rig.dir.path().join("screen"), screen).unwrap();
        let cleared = rig
            .hub
            .clear_returned_prompt(&rig.run, &identity, may_clear)
            .await;
        assert_eq!(cleared, verified, "{input:?}");
        let calls = std::fs::read_to_string(rig.dir.path().join("calls")).unwrap_or_default();
        assert_eq!(calls.matches("agent send-keys p0 ctrl+c").count(), ctrl_c);
    }
}

#[tokio::test]
async fn a_claude_interrupt_is_confirmed_by_idleness_only_once_submitted() {
    use crate::run_controls::{Action, Attempt, Identity, Outcome};
    let rig = PromptRig::new("idle");
    let interrupt = |store: &mut Store, outcome| {
        store
            .update_run(&rig.run, |r| {
                r.control_actions = vec![Attempt {
                    request_id: "int".into(),
                    action: Action::Interrupt,
                    identity: Identity::of(r, "2.1.358 (Claude Code)".into()),
                    method: "esc".into(),
                    outcome,
                    at_ms: 1,
                    detail: String::new(),
                    owner_confirmed_running_ms: None,
                    observed_absent_ms: None,
                }];
            })
            .unwrap();
    };
    for (settled, expected) in [
        (Outcome::Uncertain, Outcome::Uncertain),
        (Outcome::Submitted, Outcome::Confirmed),
    ] {
        interrupt(&mut rig.hub.store.lock().unwrap(), settled);
        let view = rig.hub.run_controls_locked(&rig.run).await.unwrap();
        assert_eq!(view.attempts[0].outcome, expected);
    }
}
