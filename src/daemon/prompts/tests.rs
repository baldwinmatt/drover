use super::*;
use crate::daemon::test_support::{authentication_hub, PromptRig};
use crate::state::DeliveryOrigin;

#[test]
fn a_failed_wake_claim_is_logged_once_per_question() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _, _) = authentication_hub(dir.path(), "{}");
    let error = anyhow::anyhow!("disk full");
    assert!(hub.log_wake_claim_failure("q-1", &error));
    assert!(!hub.log_wake_claim_failure("q-1", &error));
    assert!(!hub.log_wake_claim_failure("q-1", &error));
    assert!(hub.log_wake_claim_failure("q-2", &error));
}

#[test]
fn a_logged_wake_claim_failure_is_forgotten_once_the_question_leaves_the_claim_state() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _, _) = authentication_hub(dir.path(), "{}");
    let error = anyhow::anyhow!("disk full");
    let (waiting, delivered) = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let run = store.create_run(&ws.id, "claude", "/tmp", "test").unwrap();
        let mut ids = Vec::new();
        for _ in 0..2 {
            let q = store.ask_question(&run.id, "Which?", &[]).unwrap();
            store.data.questions.last_mut().unwrap().status = QuestionStatus::AnswerSaved;
            ids.push(q.id);
        }
        (ids[0].clone(), ids[1].clone())
    };
    for id in [&waiting, &delivered, &"gone".to_string()] {
        assert!(hub.log_wake_claim_failure(id, &error));
    }
    // Still waiting: stays logged. Left the state or deleted: forgotten.
    hub.store
        .lock()
        .unwrap()
        .data
        .questions
        .iter_mut()
        .find(|q| q.id == delivered)
        .unwrap()
        .status = QuestionStatus::Delivered;
    hub.prune_wake_claim_failures();
    assert_eq!(hub.wake_claim_failures_logged.lock().unwrap().len(), 1);
    assert!(!hub.log_wake_claim_failure(&waiting, &error));
    assert!(hub.log_wake_claim_failure(&delivered, &error));
    // A claimed question (outcome set) is forgotten too.
    hub.store
        .lock()
        .unwrap()
        .data
        .questions
        .iter_mut()
        .find(|q| q.id == waiting)
        .unwrap()
        .wake_outcome = Some(InputOutcome::Sending);
    hub.prune_wake_claim_failures();
    assert!(hub.wake_claim_failures_logged.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_verified_idle_run_sends_once_and_a_duplicate_request_returns_the_record() {
    let rig = PromptRig::new("idle");
    let first = rig.send("req-1", "do the thing").await.unwrap();
    assert_eq!(first[0].state, DeliveryState::Submitted);
    assert_eq!(first[0].origin, crate::state::DeliveryOrigin::Owner);
    let again = rig.send("req-1", "do the thing").await.unwrap();
    assert_eq!(again.len(), 1);
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.sends().len(), 1, "attempted input is never repeated");
    assert!(rig.send("req-1", "something else").await.is_err());
    assert_eq!(rig.states(), [("req-1".into(), DeliveryState::Submitted)]);
}

#[tokio::test]
async fn a_busy_run_queues_and_a_turn_start_is_the_only_delivery_evidence() {
    let rig = PromptRig::new("working");
    let queued = rig.send("req-1", "later").await.unwrap();
    assert_eq!(queued[0].state, DeliveryState::Queued);
    assert!(rig.sends().is_empty());
    rig.status("idle");
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(
        rig.states()[0].1,
        DeliveryState::Submitted,
        "idle proves nothing"
    );
    rig.status("working");
    rig.settle();
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Delivered);
}

/// Send one prompt to a pane whose last turn completed at state change 5, then
/// show it idle again with these counters and let the observation window pass.
async fn sent_then_idle_with(
    origin: DeliveryOrigin,
    state_change_seq: u64,
    completion_seq: u64,
) -> DeliveryState {
    let rig = PromptRig::new("idle");
    rig.turns(5, 5);
    rig.send("req-1", "x").await.unwrap();
    rig.turns(state_change_seq, completion_seq);
    {
        let mut store = rig.hub.store.lock().unwrap();
        store.data.deliveries[0].origin = origin;
        store.data.deliveries[0].updated_ms = crate::state::now_ms() - 61_000;
    }
    rig.hub.deliver_owner_prompts().await;
    rig.states()[0].1
}

#[tokio::test]
async fn a_turn_that_started_and_ended_between_observations_is_delivered() {
    assert_eq!(
        sent_then_idle_with(DeliveryOrigin::Owner, 7, 7).await,
        DeliveryState::Delivered
    );
}

#[tokio::test]
async fn messages_and_wait_notices_settle_from_a_completed_turn_too() {
    for origin in [DeliveryOrigin::Agent, DeliveryOrigin::Event] {
        assert_eq!(
            sent_then_idle_with(origin, 7, 7).await,
            DeliveryState::Delivered
        );
    }
}

#[tokio::test]
async fn a_state_change_that_completed_no_turn_proves_nothing() {
    // Blocked and back, say: the state moved but no new turn completed.
    assert_eq!(
        sent_then_idle_with(DeliveryOrigin::Owner, 7, 5).await,
        DeliveryState::Unknown
    );
    assert_eq!(
        sent_then_idle_with(DeliveryOrigin::Owner, 5, 5).await,
        DeliveryState::Unknown
    );
}

#[tokio::test]
async fn a_completion_is_no_evidence_when_the_send_recorded_no_counter() {
    // An older Herdr or spoke reports no counters at the time of the send.
    let rig = PromptRig::new("idle");
    rig.send("req-1", "x").await.unwrap();
    rig.turns(7, 7);
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
}

#[tokio::test]
async fn only_the_head_is_attempted_and_a_submitted_head_holds_the_queue() {
    let rig = PromptRig::new("working");
    for n in 1..=3 {
        rig.send(&format!("req-{n}"), &format!("prompt {n}"))
            .await
            .unwrap();
    }
    rig.status("idle");
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.sends().len(), 1);
    assert!(rig.sends()[0].ends_with("prompt 1"));
    // Receipt is unconfirmed, so the next prompt waits however long the pane reads idle.
    for _ in 0..3 {
        rig.settle();
        rig.hub.deliver_owner_prompts().await;
    }
    assert_eq!(rig.sends().len(), 1, "a submitted head holds the queue");
    rig.status("working");
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Delivered);
    rig.status("idle");
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.sends().len(), 1, "the settle window is a minimum gap");
    rig.settle();
    rig.hub.deliver_owner_prompts().await;
    assert!(rig.sends()[1].ends_with("prompt 2"));
    assert_eq!(
        rig.states().iter().map(|s| s.1).collect::<Vec<_>>(),
        [
            DeliveryState::Delivered,
            DeliveryState::Submitted,
            DeliveryState::Queued
        ]
    );
}

#[tokio::test]
async fn an_unobserved_submission_becomes_unknown_after_sixty_seconds_and_needs_a_dismissal() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "one").await.unwrap();
    rig.send("req-2", "two").await.unwrap();
    rig.status("idle");
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    rig.hub.store.lock().unwrap().data.deliveries[0].updated_ms = crate::state::now_ms() - 30_000;
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    rig.hub.store.lock().unwrap().data.deliveries[0].updated_ms = crate::state::now_ms() - 61_000;
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Unknown);
    assert!(rig
        .hub
        .store
        .lock()
        .unwrap()
        .data
        .unresolved_prompt(&rig.run));
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(
        rig.sends().len(),
        1,
        "an expired submission is never resent and blocks the next"
    );
    rig.hub
        .store
        .lock()
        .unwrap()
        .drop_delivery(&rig.run, "req-1")
        .unwrap();
    rig.settle();
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[1].1, DeliveryState::Submitted);
}

#[tokio::test]
async fn dropping_the_request_mid_send_leaves_unknown_never_submitting() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "slow one").await.unwrap();
    rig.status("idle");
    std::fs::write(rig.dir.path().join("slow"), "").unwrap();
    // Drop the delivery once Herdr has the text, however long reaching it takes.
    let text_reached_herdr = async {
        while rig.sends().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        () = rig.hub.deliver_owner_prompt(&rig.run) => panic!("the send was still in flight"),
        () = text_reached_herdr => {}
    }
    let record = rig.hub.store.lock().unwrap().delivery("req-1").unwrap();
    assert_eq!(record.state, DeliveryState::Unknown, "{}", record.detail);
    assert!(rig
        .hub
        .store
        .lock()
        .unwrap()
        .data
        .unresolved_prompt(&rig.run));
}

#[tokio::test]
async fn a_failed_save_after_a_send_never_leaves_submitting_in_memory() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    rig.status("idle");
    std::fs::write(rig.dir.path().join("jam"), "").unwrap();
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.sends().len(), 1);
    let state = rig
        .hub
        .store
        .lock()
        .unwrap()
        .delivery("req-1")
        .unwrap()
        .state;
    assert_eq!(
        state,
        DeliveryState::Submitted,
        "the outcome is kept in memory"
    );
    std::fs::remove_dir(rig.dir.path().join("state.json.tmp")).unwrap();
    rig.hub.store.lock().unwrap().save().unwrap();
    let disk = Store::open(rig.dir.path().join("state.json")).unwrap();
    assert_eq!(
        disk.delivery("req-1").unwrap().state,
        DeliveryState::Submitted
    );
}

#[tokio::test]
async fn the_owner_edits_no_other_origins_record_but_may_drop_queued_input() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    let mut store = rig.hub.store.lock().unwrap();
    store.data.deliveries[0].origin = crate::state::DeliveryOrigin::Handoff;
    assert!(store.edit_delivery(&rig.run, "req-1", "y").is_err());
    assert!(store.drop_delivery(&rig.run, "req-1").is_err());
    assert_eq!(store.data.deliveries[0].content, "x");
    assert_eq!(store.data.deliveries[0].state, DeliveryState::Queued);
    for origin in [
        crate::state::DeliveryOrigin::Agent,
        crate::state::DeliveryOrigin::Event,
    ] {
        store.data.deliveries[0].origin = origin;
        store.data.deliveries[0].state = DeliveryState::Queued;
        assert!(store.edit_delivery(&rig.run, "req-1", "y").is_err());
        let dropped = store.drop_delivery(&rig.run, "req-1").unwrap();
        assert_eq!(dropped.state, DeliveryState::Dropped);
    }
}

#[tokio::test]
async fn a_failed_save_rolls_back_an_edit_text_revision_and_hold() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    let jam = rig.dir.path().join("state.json.tmp");
    std::fs::create_dir(&jam).unwrap();
    let mut store = rig.hub.store.lock().unwrap();
    assert!(store.edit_delivery(&rig.run, "req-1", "y").is_err());
    assert_eq!(store.data.deliveries[0].content, "x");
    assert!(
        store.data.delivery_edits.is_empty(),
        "no revision or hold is left"
    );
    assert_eq!(store.deliveries_for(&rig.run)[0].revision, 0);
    std::fs::remove_dir(&jam).unwrap();
    assert_eq!(
        store
            .edit_delivery(&rig.run, "req-1", "y")
            .unwrap()
            .revision,
        1
    );
}

#[tokio::test]
async fn a_body_starting_with_a_dash_is_one_exact_argument_and_control_characters_are_refused() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "-x --wait --until idle").await.unwrap();
    rig.status("idle");
    rig.hub.deliver_owner_prompts().await;
    let argv = std::fs::read_to_string(rig.dir.path().join("argv")).unwrap();
    assert_eq!(argv.trim(), "ARGC=6 TEXT=-x --wait --until idle");
    let calls = std::fs::read_to_string(rig.dir.path().join("calls")).unwrap();
    assert!(
        !calls.contains(" -- "),
        "herdr rejects `--` before the text: {calls}"
    );
    for bad in ["a\u{1b}[31m", "a\rb", "a\u{7f}", "a\u{0}b", "a\u{85}b"] {
        let error = rig.send("req-bad", bad).await.unwrap_err().to_string();
        assert!(error.contains("control"), "{bad:?}: {error}");
    }
    rig.send("req-2", "two\nlines\tand a tab").await.unwrap();
}

#[tokio::test]
async fn terminal_records_are_capped_per_run_and_live_ones_are_never_pruned() {
    let rig = PromptRig::new("working");
    rig.send("live-queued", "q").await.unwrap();
    {
        let mut store = rig.hub.store.lock().unwrap();
        let template = store.delivery("live-queued").unwrap();
        for n in 0..30 {
            let mut d = template.clone();
            d.request_id = format!("old-{n:02}");
            d.state = if n % 2 == 0 {
                DeliveryState::Delivered
            } else {
                DeliveryState::Dropped
            };
            store.data.deliveries.push(d);
        }
        let mut unknown = template.clone();
        unknown.request_id = "live-unknown".into();
        unknown.state = DeliveryState::Unknown;
        store.data.deliveries.insert(0, unknown);
        let mut submitted = template.clone();
        submitted.request_id = "live-submitted".into();
        submitted.state = DeliveryState::Submitted;
        store.data.deliveries.insert(0, submitted);
        store.save().unwrap();
    }
    let all = rig.hub.store.lock().unwrap().deliveries_for(&rig.run);
    let terminal: Vec<_> = all
        .iter()
        .filter(|d| matches!(d.state, DeliveryState::Delivered | DeliveryState::Dropped))
        .map(|d| d.request_id.as_str())
        .collect();
    assert_eq!(terminal.len(), crate::state::DELIVERY_TERMINAL_CAP);
    assert_eq!(terminal.last(), Some(&"old-29"), "the newest are kept");
    assert!(!terminal.contains(&"old-00"), "the oldest go first");
    for live in ["live-queued", "live-unknown", "live-submitted"] {
        assert!(all.iter().any(|d| d.request_id == live), "{live} survived");
    }
}

#[tokio::test]
async fn an_unknown_owner_prompt_blocks_saved_answer_wakes() {
    let rig = PromptRig::new("working");
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    assert!(rig.hub.wake_eligible(&run));
    rig.send("req-1", "x").await.unwrap();
    rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Unknown;
    assert!(
        !rig.hub.wake_eligible(&run),
        "no typing into a pane with uncertain owner input"
    );
}

/// An idle Codex run whose pane shows what `codex_screen` last wrote.
fn codex_rig() -> PromptRig {
    let rig = PromptRig::new("idle");
    rig.hub.set(&rig.run, |r| r.cli = "codex".into());
    let bin = rig.dir.path().join("herdr");
    let script = std::fs::read_to_string(&bin).unwrap();
    std::fs::write(&bin, script.replace("claude", "codex")).unwrap();
    rig
}

fn codex_screen(rig: &PromptRig, reconnecting: bool) {
    let (status, footer) = if reconnecting {
        ("• Reconnecting to server… (4s)", "⌃c quit")
    } else {
        ("• Done", "? for shortcuts")
    };
    std::fs::write(
        rig.dir.path().join("screen"),
        format!("{status}\n───\n› Ask Codex to do anything\n───\n  {footer}\n"),
    )
    .unwrap();
}

#[tokio::test]
async fn an_owner_prompt_waits_while_codex_reconnects_to_its_server() {
    let rig = codex_rig();
    codex_screen(&rig, true);
    let held = rig.send("req-1", "next").await.unwrap();
    assert_eq!(held[0].state, DeliveryState::Queued);
    assert_eq!(held[0].detail, RECONNECTING_WAIT);
    assert!(rig.sends().is_empty());

    codex_screen(&rig, false);
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    assert_eq!(rig.sends().len(), 1);
}

#[tokio::test]
async fn a_saved_answer_wake_waits_while_codex_reconnects_to_its_server() {
    let rig = codex_rig();
    codex_screen(&rig, true);
    {
        let mut store = rig.hub.store.lock().unwrap();
        let q = store.ask_question(&rig.run, "Which?", &[]).unwrap();
        store.answer_question(&q.id, "A").unwrap();
        store.data.questions[0].answered_ms = Some(1);
    }
    rig.hub.wake_saved_answers().await;
    assert!(rig.sends().is_empty());
    assert!(rig.hub.store.lock().unwrap().data.questions[0]
        .wake_outcome
        .is_none());

    codex_screen(&rig, false);
    rig.hub.wake_saved_answers().await;
    assert_eq!(rig.sends().len(), 1);
}

#[tokio::test]
async fn a_delivered_prompt_is_not_expired_while_a_control_suppresses_wakes() {
    use crate::run_controls::{Action, Attempt, Identity, Outcome};
    let rig = PromptRig::new("idle");
    rig.send("req-1", "x").await.unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&rig.run, |r| {
            r.control_actions.push(Attempt {
                request_id: "c".into(),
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
    rig.status("working");
    rig.hub.store.lock().unwrap().data.deliveries[0].updated_ms = crate::state::now_ms() - 61_000;
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(
        rig.states()[0].1,
        DeliveryState::Delivered,
        "a seen turn is delivery evidence even with an unsettled control"
    );
}

/// A submitted prompt, then a run edit, then a record age.
async fn submitted_then(edit: impl FnOnce(&mut Run), age_ms: u64) -> (PromptRig, DeliveryState) {
    let rig = PromptRig::new("idle");
    rig.send("req-1", "x").await.unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&rig.run, edit)
        .unwrap();
    rig.hub.store.lock().unwrap().data.deliveries[0].updated_ms = crate::state::now_ms() - age_ms;
    rig.hub.deliver_owner_prompts().await;
    let state = rig.states()[0].1;
    (rig, state)
}

#[tokio::test]
async fn expiry_does_not_run_while_the_pane_is_merely_unobservable_for_a_while() {
    let (_rig, state) = submitted_then(|r| r.herdr_session = "other".into(), 61_000).await;
    assert_eq!(
        state,
        DeliveryState::Submitted,
        "the 60 s clock runs only while the pane is observed"
    );
}

#[tokio::test]
async fn a_submitted_prompt_has_a_wall_clock_cap_without_observation() {
    let (rig, state) = submitted_then(|r| r.herdr_session = "other".into(), 11 * 60_000).await;
    assert_eq!(state, DeliveryState::Unknown);
    assert_eq!(rig.sends().len(), 1);
}

#[tokio::test]
async fn a_reused_terminal_settles_a_submitted_prompt_as_unknown_at_once() {
    let (_rig, state) = submitted_then(|r| r.terminal_id = Some("t-other".into()), 1_000).await;
    assert_eq!(state, DeliveryState::Unknown);
}

#[tokio::test]
async fn a_gone_terminal_settles_a_submitted_prompt_as_unknown_at_once() {
    let (_rig, state) = submitted_then(
        |r| {
            r.pane_id = Some("p9".into());
            r.terminal_id = Some("t9".into());
        },
        1_000,
    )
    .await;
    assert_eq!(state, DeliveryState::Unknown);
}

#[tokio::test]
async fn a_different_pane_id_settles_a_submitted_prompt_as_unknown_at_once() {
    let (_rig, state) = submitted_then(|r| r.pane_id = Some("p9".into()), 1_000).await;
    assert_eq!(state, DeliveryState::Unknown);
}

#[tokio::test]
async fn editing_a_queued_prompt_keeps_its_place_revises_it_and_holds_the_head() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "first").await.unwrap();
    rig.send("req-2", "second").await.unwrap();
    let edited = rig
        .hub
        .store
        .lock()
        .unwrap()
        .edit_delivery(&rig.run, "req-1", "first, corrected")
        .unwrap();
    assert_eq!(edited.revision, 1);
    assert_eq!(edited.request_id, "req-1");
    assert_ne!(edited.content_hash, crate::sha256_hex(b"first"));
    let all = rig.hub.store.lock().unwrap().deliveries_for(&rig.run);
    assert_eq!(
        all.iter()
            .map(|d| d.request_id.as_str())
            .collect::<Vec<_>>(),
        ["req-1", "req-2"],
        "position is kept"
    );
    assert_eq!(
        all[1].revision, 0,
        "a prompt never edited shows no revision"
    );
    // The run goes idle at once, yet the edited head is held before it is claimed.
    rig.status("idle");
    rig.hub.deliver_owner_prompts().await;
    assert!(rig.sends().is_empty(), "held after an edit");
    rig.hub
        .store
        .lock()
        .unwrap()
        .data
        .delivery_edits
        .get_mut("req-1")
        .unwrap()
        .hold_until_ms = 0;
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.sends().len(), 1);
    assert!(
        rig.sends()[0].ends_with("first, corrected"),
        "{:?}",
        rig.sends()
    );
}

#[tokio::test]
async fn an_edit_is_refused_once_the_send_claimed_the_prompt() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .claim_delivery(&rig.run, "req-1")
        .unwrap();
    let error = rig
        .hub
        .store
        .lock()
        .unwrap()
        .edit_delivery(&rig.run, "req-1", "y")
        .unwrap_err()
        .to_string();
    assert!(error.contains("Already sending"), "{error}");
    let delivery = rig.hub.store.lock().unwrap().delivery("req-1").unwrap();
    assert_eq!(delivery.content, "x", "the claimed text is untouched");
    assert!(rig.hub.store.lock().unwrap().data.delivery_edits.is_empty());
}

#[tokio::test]
async fn an_edit_cannot_follow_a_claim_and_a_claim_cannot_skip_the_hold() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    let mut store = rig.hub.store.lock().unwrap();
    store.edit_delivery(&rig.run, "req-1", "y").unwrap();
    assert!(
        store.claim_delivery(&rig.run, "req-1").is_err(),
        "the hold applies to the claim itself"
    );
    store
        .data
        .delivery_edits
        .get_mut("req-1")
        .unwrap()
        .hold_until_ms = 0;
    let claimed = store.claim_delivery(&rig.run, "req-1").unwrap();
    assert_eq!(claimed.content, "y", "the claim sends the edited text");
    for state in [
        DeliveryState::Submitted,
        DeliveryState::Delivered,
        DeliveryState::Unknown,
    ] {
        store.data.deliveries[0].state = state;
        assert!(store.edit_delivery(&rig.run, "req-1", "z").is_err());
    }
    assert_eq!(store.data.deliveries[0].content, "y");
}

#[tokio::test]
async fn only_queued_prompts_can_be_edited_and_the_text_rules_still_apply() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    let mut store = rig.hub.store.lock().unwrap();
    assert!(store.edit_delivery(&rig.run, "req-1", "  ").is_err());
    assert!(store
        .edit_delivery(&rig.run, "req-1", &"a".repeat(8 * 1024 + 1))
        .is_err());
    assert!(store
        .edit_delivery(&rig.run, "req-1", "a\u{1b}[31m")
        .is_err());
    assert!(store.edit_delivery(&rig.run, "nope", "ok").is_err());
    assert!(store.edit_delivery("other-run", "req-1", "ok").is_err());
    assert_eq!(store.data.deliveries[0].content, "x");
    assert!(
        store.data.delivery_edits.is_empty(),
        "a refusal changes nothing"
    );
    // The same text again is a no-op, so a retried edit adds no revision.
    let same = store.edit_delivery(&rig.run, "req-1", "x").unwrap();
    assert_eq!(same.revision, 0);
    store.edit_delivery(&rig.run, "req-1", "x2").unwrap();
    let again = store.edit_delivery(&rig.run, "req-1", "x2").unwrap();
    assert_eq!(again.revision, 1);
    store.edit_delivery(&rig.run, "req-1", "x3").unwrap();
    assert_eq!(store.deliveries_for(&rig.run)[0].revision, 2);
    store.drop_delivery(&rig.run, "req-1").unwrap();
    assert!(store.edit_delivery(&rig.run, "req-1", "x4").is_err());
    assert_eq!(store.data.deliveries[0].state, DeliveryState::Dropped);
}

#[tokio::test]
async fn an_edit_survives_restart_and_never_reaches_the_ledger_text() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .edit_delivery(&rig.run, "req-1", "SECRET_EDIT")
        .unwrap();
    let reopened = crate::state::Store::open(crate::state::state_path(rig.dir.path())).unwrap();
    let view = reopened.deliveries_for(&rig.run);
    assert_eq!(view[0].revision, 1);
    assert_eq!(view[0].content, "SECRET_EDIT");
    let ledger = std::fs::read_dir(rig.dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains("ledger"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .collect::<String>();
    assert!(!ledger.contains("SECRET_EDIT"));
}

#[tokio::test]
async fn a_lost_reply_retry_of_the_original_text_returns_the_edited_record() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "ORIG_BODY_7").await.unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .edit_delivery(&rig.run, "req-1", "edited")
        .unwrap();
    // The client never saw the first reply and retries the original text.
    let again = rig.send("req-1", "ORIG_BODY_7").await.unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].content, "edited", "the record is unchanged");
    assert_eq!(again[0].revision, 1);
    // The edited text under the same ID is the existing record too.
    assert_eq!(rig.send("req-1", "edited").await.unwrap().len(), 1);
    // Text never sent under this ID is still refused.
    let error = rig.send("req-1", "something else").await.unwrap_err();
    assert!(error.to_string().contains("different prompt"), "{error}");
    assert!(rig.sends().is_empty());
    // No earlier body is kept: only a salted hash of the original.
    let state = std::fs::read_to_string(crate::state::state_path(rig.dir.path())).unwrap();
    assert!(!state.contains("ORIG_BODY_7"), "{state}");
}

#[tokio::test]
async fn each_state_refuses_an_edit_with_its_own_reason() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    let mut store = rig.hub.store.lock().unwrap();
    for (state, want) in [
        (DeliveryState::Submitting, "Already sending"),
        (DeliveryState::Submitted, "Already sent"),
        (DeliveryState::Delivered, "Already sent"),
        (DeliveryState::Unknown, "dismiss it first"),
        (DeliveryState::Failed, "Nothing was sent"),
        (DeliveryState::Dropped, "was dropped"),
    ] {
        store.data.deliveries[0].state = state;
        let error = store
            .edit_delivery(&rig.run, "req-1", "y")
            .unwrap_err()
            .to_string();
        assert!(error.contains(want), "{state:?}: {error}");
    }
}

#[tokio::test]
async fn dismissing_twice_returns_the_existing_record() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Unknown;
    let mut store = rig.hub.store.lock().unwrap();
    let first = store.drop_delivery(&rig.run, "req-1").unwrap();
    let again = store.drop_delivery(&rig.run, "req-1").unwrap();
    assert_eq!(first.dismissed_ms, again.dismissed_ms);
}

#[tokio::test]
async fn an_exit_after_submission_settles_the_prompt_as_unknown_at_once() {
    let rig = PromptRig::new("idle");
    rig.send("req-1", "x").await.unwrap();
    rig.status("working");
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&rig.run, |r| r.exited_ms = Some(1))
        .unwrap();
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Unknown);
    assert!(rig
        .hub
        .store
        .lock()
        .unwrap()
        .data
        .unresolved_prompt(&rig.run));
}

#[tokio::test]
async fn a_snapshot_taken_before_the_submission_is_not_delivery_evidence() {
    let rig = PromptRig::new("idle");
    let before = crate::state::now_ms() - 5_000;
    rig.send("req-1", "x").await.unwrap();
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    let panes: Vec<Pane> = serde_json::from_value(serde_json::json!([{"pane_id":"p0","terminal_id":"t0","agent":"claude","agent_session":"s0","agent_status":"working","focused":false}])).unwrap();
    rig.hub.observe_prompt_delivery(&run, &panes, before);
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    rig.hub
        .observe_prompt_delivery(&run, &panes, crate::state::now_ms() + 1);
    assert_eq!(rig.states()[0].1, DeliveryState::Delivered);
}

#[tokio::test]
async fn wakes_do_not_type_while_a_prompt_is_in_flight_or_settling() {
    let rig = PromptRig::new("idle");
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    rig.send("req-1", "x").await.unwrap();
    assert!(!rig.hub.wake_eligible(&run), "submitted");
    rig.hub.store.lock().unwrap().data.deliveries[0].state = DeliveryState::Submitting;
    assert!(!rig.hub.wake_eligible(&run), "submitting");
    {
        let mut s = rig.hub.store.lock().unwrap();
        s.data.deliveries[0].state = DeliveryState::Delivered;
        s.data.deliveries[0].updated_ms = crate::state::now_ms();
    }
    assert!(!rig.hub.wake_eligible(&run), "inside the settle window");
    rig.settle();
    assert!(rig.hub.wake_eligible(&run), "after the settle window");
}

#[tokio::test]
async fn a_queued_prompt_behind_a_wake_records_why_it_waits() {
    use crate::state::InputOutcome;
    let rig = PromptRig::new("idle");
    let question = rig
        .hub
        .store
        .lock()
        .unwrap()
        .ask_question(&rig.run, "Which?", &[])
        .unwrap()
        .id;
    rig.hub
        .store
        .lock()
        .unwrap()
        .enqueue_owner_prompt(&rig.run, "req-1", "go")
        .unwrap();
    let detail = || {
        rig.hub
            .store
            .lock()
            .unwrap()
            .delivery("req-1")
            .unwrap()
            .detail
    };
    // A wake still being typed: nothing is delivered, and the note says why.
    rig.hub
        .store
        .lock()
        .unwrap()
        .set_wake_outcome(&question, InputOutcome::Sending)
        .unwrap();
    rig.hub.deliver_owner_prompt(&rig.run).await;
    assert!(rig.sends().is_empty(), "the wake holds the prompt back");
    assert_eq!(rig.states()[0].1, DeliveryState::Queued);
    assert!(
        detail().contains("saved answer is being delivered"),
        "{}",
        detail()
    );
    // A different wait (the pane is busy) is still noted while a wake is
    // sending; and a typed wake inside its window notes the saved answer.
    rig.hub
        .store
        .lock()
        .unwrap()
        .set_wake_outcome(&question, InputOutcome::Submitted)
        .unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .note_delivery_wait(&rig.run, "req-1", "stale");
    rig.hub.deliver_owner_prompt(&rig.run).await;
    assert!(rig.sends().is_empty());
    assert!(
        detail().contains("saved answer is being delivered"),
        "{}",
        detail()
    );
    // Once the window has passed the prompt is delivered as before.
    rig.hub
        .store
        .lock()
        .unwrap()
        .backdate_wake_marker(&rig.run, crate::state::DELIVERY_SETTLE_MS);
    rig.hub.deliver_owner_prompt(&rig.run).await;
    assert_eq!(rig.sends().len(), 1);
}

#[tokio::test]
async fn the_pane_wait_note_is_recorded_even_while_a_wake_is_sending() {
    use crate::state::InputOutcome;
    let rig = PromptRig::new("working");
    let question = rig
        .hub
        .store
        .lock()
        .unwrap()
        .ask_question(&rig.run, "Which?", &[])
        .unwrap()
        .id;
    rig.hub
        .store
        .lock()
        .unwrap()
        .enqueue_owner_prompt(&rig.run, "req-1", "go")
        .unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .set_wake_outcome(&question, InputOutcome::Sending)
        .unwrap();
    rig.hub
        .hold_owner_prompt(&rig.run, "Waiting for the run to be verified idle");
    let detail = rig
        .hub
        .store
        .lock()
        .unwrap()
        .delivery("req-1")
        .unwrap()
        .detail;
    assert_eq!(detail, "Waiting for the run to be verified idle");
}

#[tokio::test]
async fn two_answered_questions_on_one_run_are_woken_a_settle_window_apart() {
    let rig = PromptRig::new("idle");
    let (first, second) = {
        let mut store = rig.hub.store.lock().unwrap();
        let mut ids = Vec::new();
        for n in 0..2 {
            let q = store.ask_question(&rig.run, &format!("Q{n}"), &[]).unwrap();
            store.answer_question(&q.id, "A").unwrap();
            store
                .data
                .questions
                .iter_mut()
                .find(|item| item.id == q.id)
                .unwrap()
                .answered_ms = Some(0);
            ids.push(q.id);
        }
        (ids[0].clone(), ids[1].clone())
    };
    let outcome = |id: &str| {
        rig.hub
            .store
            .lock()
            .unwrap()
            .question(id)
            .unwrap()
            .wake_outcome
    };
    rig.hub.wake_saved_answers().await;
    assert_eq!(outcome(&first), Some(InputOutcome::Submitted));
    assert_eq!(outcome(&second), None);
    // The second tick lands inside the window: no wake typed behind the first.
    rig.hub.wake_saved_answers().await;
    assert_eq!(outcome(&second), None, "inside the settle window");
    assert_eq!(rig.sends().len(), 1);
    rig.hub
        .store
        .lock()
        .unwrap()
        .backdate_wake_marker(&rig.run, crate::state::DELIVERY_SETTLE_MS);
    rig.hub.wake_saved_answers().await;
    assert_eq!(outcome(&second), Some(InputOutcome::Submitted));
    assert_eq!(rig.sends().len(), 2);
}

#[tokio::test]
async fn a_dropped_send_still_settles_when_the_store_mutex_is_poisoned() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .claim_delivery(&rig.run, "req-1")
        .unwrap();
    let hub = rig.hub.clone();
    let _ = std::thread::spawn(move || {
        let _guard = hub.store.lock().unwrap();
        panic!("poison the store");
    })
    .join();
    assert!(rig.hub.store.is_poisoned());
    drop(PromptDelivery {
        store: &rig.hub.store,
        run_id: &rig.run,
        request_id: "req-1",
        armed: true,
    });
    let state = rig
        .hub
        .store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .data
        .deliveries[0]
        .state;
    assert_eq!(state, DeliveryState::Unknown);
}

#[tokio::test]
async fn content_hashes_are_salted_per_record_and_an_exited_run_is_refused_at_enqueue() {
    let rig = PromptRig::new("working");
    let a = rig.send("req-a", "yes").await.unwrap();
    let b = rig.send("req-b", "yes").await.unwrap();
    assert_ne!(
        a[0].content_hash, b[1].content_hash,
        "same text, different salt"
    );
    assert_ne!(
        a[0].content_hash,
        crate::sha256_hex(b"yes"),
        "no bare hash of a short prompt"
    );
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&rig.run, |r| r.exited_ms = Some(1))
        .unwrap();
    let error = rig
        .hub
        .store
        .lock()
        .unwrap()
        .enqueue_owner_prompt(&rig.run, "req-c", "z")
        .unwrap_err()
        .to_string();
    assert!(error.contains("exited"), "{error}");
}

#[tokio::test]
async fn a_sixth_queued_prompt_is_refused_with_a_reason() {
    let rig = PromptRig::new("working");
    for n in 1..=5 {
        rig.send(&format!("req-{n}"), "x").await.unwrap();
    }
    let error = rig.send("req-6", "x").await.unwrap_err().to_string();
    assert!(error.contains("Queue full"), "{error}");
    assert_eq!(rig.states().len(), 5);
    let error = rig
        .send("req-7", &"y".repeat(crate::state::DELIVERY_MAX_BYTES + 1))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("limit"), "{error}");
    assert!(rig.send("req-8", "   ").await.is_err());
}

#[tokio::test]
async fn a_native_approval_holds_the_queue_and_disables_new_sends() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "after approval").await.unwrap();
    rig.status("blocked");
    rig.hub.deliver_owner_prompts().await;
    assert!(
        rig.sends().is_empty(),
        "text is never sent into an approval"
    );
    let held = rig.hub.store.lock().unwrap().delivery("req-1").unwrap();
    assert!(held.detail.contains("native approval"), "{}", held.detail);
    let error = rig.send("req-2", "more").await.unwrap_err().to_string();
    assert!(error.contains("native approval"), "{error}");
    rig.status("idle");
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
}

#[tokio::test]
async fn an_unverifiable_pane_counts_as_busy() {
    let rig = PromptRig::new("idle");
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&rig.run, |r| r.terminal_id = Some("other".into()))
        .unwrap();
    let error = rig.send("req-1", "x").await.unwrap_err().to_string();
    assert!(error.contains("unverified"), "{error}");
    assert!(rig.sends().is_empty());
}

#[tokio::test]
async fn an_uncertain_send_is_never_retried_and_holds_later_prompts_until_dismissed() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "first").await.unwrap();
    rig.send("req-2", "second").await.unwrap();
    rig.status("idle");
    rig.fail_sends();
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Unknown);
    for _ in 0..3 {
        rig.settle();
        rig.hub.deliver_owner_prompts().await;
    }
    assert_eq!(
        rig.sends().len(),
        1,
        "an unknown head is never retried and blocks the next"
    );
    assert_eq!(rig.states()[1].1, DeliveryState::Queued);
    // The existing uncertain-input attention condition applies.
    assert!(rig
        .hub
        .store
        .lock()
        .unwrap()
        .data
        .unresolved_prompt(&rig.run));
    let gate = rig.hub.prompt_gate(
        &rig.hub.recorded_run(&rig.run).unwrap(),
        &rig.hub.host_panes(LOCAL_HOST).await,
    );
    assert!(
        !gate.enabled && gate.reason.contains("uncertain"),
        "{}",
        gate.reason
    );
    let controls = rig.hub.run_controls_locked(&rig.run).await.unwrap();
    assert!(!controls.exit.enabled && !controls.interrupt.enabled);
    let codes = rig
        .hub
        .store
        .lock()
        .unwrap()
        .data
        .archive_warning_codes(&rig.run);
    assert!(
        codes.contains(&"uncertain_input".to_string()),
        "unknown input is an archive warning: {codes:?}"
    );
    // Dismissing keeps the evidence and lets the next prompt go.
    std::fs::remove_file(rig.dir.path().join("fail")).unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .drop_delivery(&rig.run, "req-1")
        .unwrap();
    assert_eq!(rig.states()[0].1, DeliveryState::Unknown);
    rig.hub.deliver_owner_prompts().await;
    let second = rig.hub.store.lock().unwrap().delivery("req-2").unwrap();
    assert_eq!(second.state, DeliveryState::Submitted, "{}", second.detail);
}

#[tokio::test]
async fn an_edit_or_drop_loses_to_a_send_that_already_claimed_the_prompt() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .claim_delivery(&rig.run, "req-1")
        .unwrap();
    let error = rig
        .hub
        .store
        .lock()
        .unwrap()
        .drop_delivery(&rig.run, "req-1")
        .unwrap_err()
        .to_string();
    assert!(error.contains("Already sending"), "{error}");
    let again = rig
        .hub
        .store
        .lock()
        .unwrap()
        .claim_delivery(&rig.run, "req-1");
    assert!(again.is_err(), "a claimed prompt cannot be claimed twice");
}

#[tokio::test]
async fn a_queued_prompt_can_be_dropped_and_is_never_sent() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .drop_delivery(&rig.run, "req-1")
        .unwrap();
    rig.status("idle");
    rig.hub.deliver_owner_prompts().await;
    assert!(rig.sends().is_empty());
    assert_eq!(rig.states()[0].1, DeliveryState::Dropped);
}

#[tokio::test]
async fn an_exited_run_fails_its_queue_with_proof_nothing_was_sent() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "x").await.unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&rig.run, |r| r.exited_ms = Some(1))
        .unwrap();
    rig.hub.deliver_owner_prompts().await;
    let record = rig.hub.store.lock().unwrap().delivery("req-1").unwrap();
    assert_eq!(record.state, DeliveryState::Failed);
    assert!(record.detail.contains("nothing was sent"));
}

#[tokio::test]
async fn bodies_appear_only_in_run_detail_never_in_summaries_or_the_ledger() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "SECRET-BODY-TEXT").await.unwrap();
    rig.status("idle");
    rig.hub.deliver_owner_prompts().await;
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    let panes = rig.hub.host_panes(&run.host).await;
    let summary = serde_json::to_string(&crate::run_list::RunSummary::from(
        rig.hub.view(run.clone(), &panes).await,
    ))
    .unwrap();
    assert!(!summary.contains("SECRET-BODY-TEXT"));
    let plain = serde_json::to_string(&rig.hub.view(run, &panes).await).unwrap();
    assert!(
        !plain.contains("SECRET-BODY-TEXT"),
        "only detail carries bodies"
    );
    let ledger = rig.hub.store.lock().unwrap().ledger_events().unwrap();
    let text = serde_json::to_string(&ledger).unwrap();
    assert!(!text.contains("SECRET-BODY-TEXT"));
    let events: Vec<_> = ledger.iter().filter(|e| e.kind == "owner_prompt").collect();
    assert!(events.len() >= 2, "queued and submitted are both recorded");
    let hash = rig
        .hub
        .store
        .lock()
        .unwrap()
        .delivery("req-1")
        .unwrap()
        .content_hash;
    assert_ne!(hash, crate::sha256_hex(b"SECRET-BODY-TEXT"));
    assert!(events
        .iter()
        .all(|e| e.reference.as_deref() == Some("req-1")
            && e.actor
                == if e.outcome.as_deref().unwrap().starts_with("queued") {
                    "owner"
                } else {
                    "hub"
                }
            && e.outcome.as_deref().unwrap().contains(&hash)));
    let detail = rig.hub.owner_prompts(&rig.run).await.unwrap();
    assert!(serde_json::to_string(&detail)
        .unwrap()
        .contains("SECRET-BODY-TEXT"));
}

#[tokio::test]
async fn the_owner_endpoint_cannot_create_other_origins() {
    let rig = PromptRig::new("working");
    let queued = rig.send("req-1", "x").await.unwrap();
    assert_eq!(queued[0].origin, crate::state::DeliveryOrigin::Owner);
    let body = serde_json::json!({"op":"queue_owner_prompt","run_id":rig.run,"request_id":"r","content":"x","origin":"agent"});
    let parsed: Request = serde_json::from_value(body).unwrap();
    let Request::QueueOwnerPrompt { .. } = parsed else {
        panic!()
    };
    // An extra origin field is ignored: the record is still an owner record.
    let record = rig
        .hub
        .store
        .lock()
        .unwrap()
        .enqueue_owner_prompt(&rig.run, "r", "x")
        .unwrap();
    assert_eq!(record.origin, crate::state::DeliveryOrigin::Owner);
}

#[tokio::test]
async fn restart_resumes_queued_and_turns_submitting_into_unknown() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "a").await.unwrap();
    rig.send("req-2", "b").await.unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .claim_delivery(&rig.run, "req-1")
        .unwrap();
    let reopened = Store::open(rig.dir.path().join("state.json")).unwrap();
    let states: Vec<_> = reopened
        .deliveries_for(&rig.run)
        .iter()
        .map(|d| d.state)
        .collect();
    assert_eq!(states, [DeliveryState::Unknown, DeliveryState::Queued]);
    assert!(reopened.data.unresolved_prompt(&rig.run));
    assert!(
        reopened.next_deliverable(&rig.run, u64::MAX).is_none(),
        "attempted input is never re-sent"
    );
}

#[tokio::test]
async fn prompt_records_follow_run_deletion() {
    let rig = PromptRig::new("working");
    rig.send("req-1", "a").await.unwrap();
    let mut store = rig.hub.store.lock().unwrap();
    store.data.runs.retain(|r| r.id != rig.run);
    store.save().unwrap();
    assert!(store.data.deliveries.is_empty());
}

#[tokio::test]
async fn an_owner_prompt_waits_while_claude_s_input_box_holds_a_draft() {
    let rig = PromptRig::new("idle");
    rig.claude_box("❯\u{a0}draft words");
    let held = rig.send("req-1", "next").await.unwrap();
    assert_eq!(held[0].state, DeliveryState::Queued);
    assert_eq!(held[0].detail, crate::herdr::DRAFT_WAIT);
    assert!(rig.sends().is_empty());

    rig.claude_box("❯\u{a0}");
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.states()[0].1, DeliveryState::Submitted);
    assert_eq!(rig.sends().len(), 1);
}

#[tokio::test]
async fn an_owner_prompt_waits_while_claude_shows_a_history_search() {
    let rig = PromptRig::new("idle");
    rig.claude_screen("──────────\n  Search prompts · everywhere\n  ⌕ Filter history…\n");
    let held = rig.send("req-1", "next").await.unwrap();
    assert_eq!(held[0].state, DeliveryState::Queued);
    assert_eq!(held[0].detail, crate::herdr::NO_BOX_WAIT);
    assert!(rig.sends().is_empty());

    rig.claude_box("❯\u{a0}");
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.sends().len(), 1);
}

#[tokio::test]
async fn a_saved_answer_wake_waits_while_claude_s_input_box_holds_a_draft() {
    let rig = PromptRig::new("idle");
    rig.claude_box("❯\u{a0}draft words");
    {
        let mut store = rig.hub.store.lock().unwrap();
        let q = store.ask_question(&rig.run, "Which?", &[]).unwrap();
        store.answer_question(&q.id, "A").unwrap();
        store.data.questions[0].answered_ms = Some(1);
    }
    let question = || rig.hub.store.lock().unwrap().data.questions[0].clone();

    rig.hub.wake_saved_answers().await;
    assert!(rig.sends().is_empty());
    assert_eq!(question().wake_outcome, None);
    assert_eq!(
        question().wake_wait.as_deref(),
        Some(crate::herdr::DRAFT_WAIT)
    );

    rig.claude_box("❯\u{a0}");
    rig.hub.wake_saved_answers().await;
    assert_eq!(rig.sends().len(), 1);
    assert_eq!(question().wake_wait, None);
}
