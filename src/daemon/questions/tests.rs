use crate::daemon::test_support::hub;
use crate::daemon::*;

#[tokio::test]
async fn dismissal_requires_verified_absence_and_is_audited_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("herdr");
    let panes = dir.path().join("panes");
    std::fs::write(&bin, format!("#!/bin/sh\ncat '{}'\n", panes.display())).unwrap();
    std::fs::write(
        &panes,
        r#"{"panes":[{"pane_id":"w2:p2","terminal_id":"recorded"}]}"#,
    )
    .unwrap();
    let mut hub = hub(dir.path());
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
    let question = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Archive").unwrap();
        let workstream = store.create_workstream(&project.id, "Runs").unwrap();
        let run = store
            .create_run(&workstream.id, "claude", "/tmp", "none")
            .unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("recorded".into());
                r.agent_session = Some("original-conversation".into());
                r.exited_ms = Some(1);
            })
            .unwrap();
        let q = store
            .ask_question(&run.id, "Keep this question?", &[])
            .unwrap();
        store.answer_question(&q.id, "Keep this answer").unwrap()
    };
    let request = || {
        serde_json::from_value(serde_json::json!({
            "op": "dismiss_question", "question_id": question.id
        }))
        .expect("owner dismissal request must be supported")
    };
    assert!(matches!(hub.handle(request()).await, Response::Err { .. }));
    std::fs::write(
        &panes,
        r#"{"panes":[{"pane_id":"w1:p1","terminal_id":"recorded"}]}"#,
    )
    .unwrap();
    assert!(matches!(hub.handle(request()).await, Response::Err { .. }));
    std::fs::write(&panes, r#"{"panes":[]}"#).unwrap();
    let fault = dir.path().join("state.json.tmp");
    std::fs::create_dir(&fault).unwrap();
    assert!(matches!(hub.handle(request()).await, Response::Err { .. }));
    assert_eq!(
        hub.store.lock().unwrap().question(&question.id),
        Some(&question)
    );
    std::fs::remove_dir(&fault).unwrap();
    assert!(matches!(
        hub.handle(request()).await,
        Response::Question { ok: true, .. }
    ));
    drop(hub);
    let store = Store::open(dir.path().join("state.json")).unwrap();
    let saved = serde_json::to_value(store.question(&question.id).unwrap()).unwrap();
    assert_eq!(saved["status"], "dismissed");
    assert_eq!(saved["text"], question.text);
    assert_eq!(saved["answer"], "Keep this answer");
    let events = store.ledger_events().unwrap();
    let matching: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "question_dismissed")
        .collect();
    assert_eq!(matching.len(), 1);
    assert_eq!(matching[0].actor, "owner");
    assert_eq!(matching[0].outcome.as_deref(), Some(question.id.as_str()));
    assert!(matching[0].at_ms >= question.answered_ms.unwrap());
}

#[tokio::test]
async fn batch_dismissal_requires_verified_absence_rolls_back_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("herdr");
    let panes = dir.path().join("panes");
    std::fs::write(&bin, format!("#!/bin/sh\ncat '{}'\n", panes.display())).unwrap();
    std::fs::write(
        &panes,
        r#"{"panes":[{"pane_id":"w2:p2","terminal_id":"recorded"}]}"#,
    )
    .unwrap();
    let mut hub = hub(dir.path());
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
    let (run_id, batch) = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Archive").unwrap();
        let workstream = store.create_workstream(&project.id, "Runs").unwrap();
        let run = store
            .create_run(&workstream.id, "claude", "/tmp", "none")
            .unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("recorded".into());
                r.agent_session = Some("original-conversation".into());
                r.exited_ms = Some(1);
            })
            .unwrap();
        let input = |text: &str| crate::state::BatchQuestionInput {
            text: text.into(),
            choices: vec![],
            recommendation: None,
        };
        let view = store
            .ask_question_batch(&run.id, "batch-request", vec![input("One?"), input("Two?")])
            .unwrap();
        // One question is answered and saved; its answer must be retained.
        let view = store
            .answer_question_batch(
                &view.batch.id,
                crate::state::BatchSubmission {
                    request_id: "answer-one".into(),
                    version: view.batch.version,
                    answers: vec![crate::state::BatchAnswer {
                        question_id: view.questions[0].id.clone(),
                        answer: "Keep this answer".into(),
                        note: None,
                    }],
                    shared_note: None,
                },
            )
            .unwrap();
        (run.id, view.batch.id)
    };
    let request = || Request::DismissQuestionBatch {
        batch_id: batch.clone(),
    };
    let open = |hub: &Hub| {
        hub.store
            .lock()
            .unwrap()
            .data
            .questions
            .iter()
            .filter(|q| q.run_id == run_id && q.status.is_open())
            .count()
    };
    // Live terminal, then same terminal id: absence is not verified.
    assert!(matches!(hub.handle(request()).await, Response::Err { .. }));
    assert_eq!(open(&hub), 2);
    std::fs::write(&panes, r#"{"panes":[]}"#).unwrap();
    // A failed save rolls back every question and the batch version.
    let before = hub.store.lock().unwrap().data.clone();
    let fault = dir.path().join("state.json.tmp");
    std::fs::create_dir(&fault).unwrap();
    assert!(matches!(hub.handle(request()).await, Response::Err { .. }));
    assert_eq!(hub.store.lock().unwrap().data.questions, before.questions);
    assert_eq!(
        hub.store.lock().unwrap().data.question_batches,
        before.question_batches
    );
    std::fs::remove_dir(&fault).unwrap();
    assert!(matches!(
        hub.handle(request()).await,
        Response::QuestionBatch { ok: true, .. }
    ));
    assert_eq!(open(&hub), 0);
    // Repeating is idempotent and records no second event.
    assert!(matches!(
        hub.handle(request()).await,
        Response::QuestionBatch { ok: true, .. }
    ));
    drop(hub);
    let store = Store::open(dir.path().join("state.json")).unwrap();
    let view = store.question_batch(&run_id, &batch).unwrap();
    assert!(view
        .questions
        .iter()
        .all(|q| q.status == crate::state::QuestionStatus::Dismissed));
    assert_eq!(
        view.questions[0].answer.as_deref(),
        Some("Keep this answer")
    );
    assert_eq!(view.questions[0].text, "One?");
    let events = store.ledger_events().unwrap();
    let matching: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "question_dismissed")
        .collect();
    assert_eq!(matching.len(), 2);
    assert!(matching.iter().all(|e| e.actor == "owner" && e.at_ms > 0));
}

/// A hub whose recorded terminal is verifiably absent, with one batch of
/// `count` questions, the first `deliver` of them answered and delivered.
fn absent_terminal_batch(dir: &Path, count: usize, deliver: usize) -> (Arc<Hub>, String) {
    let bin = dir.join("herdr");
    std::fs::write(&bin, "#!/bin/sh\necho '{\"panes\":[]}'\n").unwrap();
    let mut hub = hub(dir);
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
    let batch = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Dismiss").unwrap();
        let workstream = store.create_workstream(&project.id, "Runs").unwrap();
        let run = store
            .create_run(&workstream.id, "claude", "/tmp", "none")
            .unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("recorded".into());
                r.exited_ms = Some(1);
            })
            .unwrap();
        let inputs = (0..count)
            .map(|n| crate::state::BatchQuestionInput {
                text: format!("Q{n}?"),
                choices: vec![],
                recommendation: None,
            })
            .collect();
        let view = store
            .ask_question_batch(&run.id, "batch-request", inputs)
            .unwrap();
        let ids: Vec<String> = view.questions.iter().map(|q| q.id.clone()).collect();
        let view = store
            .answer_question_batch(
                &view.batch.id,
                crate::state::BatchSubmission {
                    request_id: "answer".into(),
                    version: view.batch.version,
                    answers: ids
                        .iter()
                        .map(|id| crate::state::BatchAnswer {
                            question_id: id.clone(),
                            answer: "Yes".into(),
                            note: None,
                        })
                        .collect(),
                    shared_note: None,
                },
            )
            .unwrap();
        for id in ids.iter().take(deliver) {
            store.confirm_delivery(id).unwrap();
        }
        view.batch.id
    };
    (hub, batch)
}

fn dismissed_events(hub: &Hub) -> usize {
    hub.store
        .lock()
        .unwrap()
        .ledger_events()
        .unwrap()
        .iter()
        .filter(|e| e.kind == "question_dismissed")
        .count()
}

#[tokio::test]
async fn repeating_a_batch_dismissal_returns_the_recorded_state_without_a_new_event() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, batch) = absent_terminal_batch(dir.path(), 2, 0);
    let request = || Request::DismissQuestionBatch {
        batch_id: batch.clone(),
    };
    let Response::QuestionBatch { view: first, .. } = hub.handle(request()).await else {
        panic!("first dismissal must succeed");
    };
    assert_eq!(dismissed_events(&hub), 2);
    let Response::QuestionBatch {
        ok, view: second, ..
    } = hub.handle(request()).await
    else {
        panic!("a repeat must return the recorded batch, not an error");
    };
    assert!(ok);
    assert_eq!(second.batch.version, first.batch.version);
    assert!(second
        .questions
        .iter()
        .all(|q| q.status == crate::state::QuestionStatus::Dismissed));
    assert_eq!(dismissed_events(&hub), 2, "no event for the repeat");
}

#[tokio::test]
async fn dismissing_a_mixed_batch_dismisses_only_the_open_questions() {
    use crate::state::QuestionStatus::{Delivered, Dismissed};
    let dir = tempfile::tempdir().unwrap();
    let (hub, batch) = absent_terminal_batch(dir.path(), 2, 1);
    let request = || Request::DismissQuestionBatch {
        batch_id: batch.clone(),
    };
    let Response::QuestionBatch { view, .. } = hub.handle(request()).await else {
        panic!("a batch with an open question must be dismissible");
    };
    let statuses: Vec<_> = view.questions.iter().map(|q| q.status).collect();
    assert_eq!(statuses, vec![Delivered, Dismissed]);
    assert_eq!(dismissed_events(&hub), 1, "only the open question");
    // Now some Dismissed and some Delivered, none open: a repeat is Ok.
    let Response::QuestionBatch { view: again, .. } = hub.handle(request()).await else {
        panic!("a repeat on a mixed settled batch must succeed");
    };
    let statuses: Vec<_> = again.questions.iter().map(|q| q.status).collect();
    assert_eq!(statuses, vec![Delivered, Dismissed]);
    assert_eq!(again.batch.version, view.batch.version);
    assert_eq!(dismissed_events(&hub), 1);
}

#[tokio::test]
async fn batch_dismissal_refuses_a_batch_with_nothing_dismissed() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let (batch, question_ids) = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Dismiss").unwrap();
        let workstream = store.create_workstream(&project.id, "Runs").unwrap();
        let run = store
            .create_run(&workstream.id, "claude", "/tmp", "none")
            .unwrap();
        let view = store
            .ask_question_batch(
                &run.id,
                "batch-request",
                vec![crate::state::BatchQuestionInput {
                    text: "One?".into(),
                    choices: vec![],
                    recommendation: None,
                }],
            )
            .unwrap();
        let ids: Vec<String> = view.questions.iter().map(|q| q.id.clone()).collect();
        let view = store
            .answer_question_batch(
                &view.batch.id,
                crate::state::BatchSubmission {
                    request_id: "answer-one".into(),
                    version: view.batch.version,
                    answers: vec![crate::state::BatchAnswer {
                        question_id: ids[0].clone(),
                        answer: "Yes".into(),
                        note: None,
                    }],
                    shared_note: None,
                },
            )
            .unwrap();
        for id in &ids {
            store.confirm_delivery(id).unwrap();
        }
        (view.batch.id, ids)
    };
    let events = |hub: &Hub| {
        hub.store
            .lock()
            .unwrap()
            .ledger_events()
            .unwrap()
            .iter()
            .filter(|e| e.kind == "question_dismissed")
            .count()
    };
    assert!(hub
        .store
        .lock()
        .unwrap()
        .question(&question_ids[0])
        .is_some_and(|q| { q.status == crate::state::QuestionStatus::Delivered }));
    assert!(matches!(
        hub.handle(Request::DismissQuestionBatch {
            batch_id: batch.clone()
        })
        .await,
        Response::Err { .. }
    ));
    assert!(hub
        .store
        .lock()
        .unwrap()
        .dismiss_question_batch(&batch)
        .is_err());
    assert_eq!(events(&hub), 0);
}
