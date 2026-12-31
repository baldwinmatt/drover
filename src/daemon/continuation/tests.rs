use super::*;
use crate::daemon::test_support::hub;

/// A run whose latest continuation is a resume with this request id.
fn run_resuming(request: &str) -> crate::state::Run {
    let dir = tempfile::tempdir().unwrap();
    let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
    let project = store.create_project("P").unwrap();
    let ws = store.create_workstream(&project.id, "W").unwrap();
    let mut run = store.create_run(&ws.id, "codex", "/tmp", "demo").unwrap();
    run.continuations.push(
        serde_json::from_value(serde_json::json!({
            "request_id": request,
            "preview": {
                "action": "resume",
                "run_id": run.id,
                "settings": {
                    "workflow_id": "", "workflow_revision": 0, "workflow_name": "",
                    "host": "local", "cwd": "/tmp", "cli": "codex", "model": null,
                    "instructions": "", "prompt": "", "final_prompt": ""
                },
                "target": {"backend": "tui", "session": "demo", "socket": null, "machine": null},
                "spoke_id": null, "exited_ms": null, "native_session": null, "method": ""
            },
            "result_run_id": run.id,
            "at_ms": 1,
            "previous_pane": null, "previous_terminal": null,
            "previous_completed_ms": null,
            "previous_reported_status": null, "previous_reported_ms": null
        }))
        .unwrap(),
    );
    run
}
#[test]
fn a_resume_is_looked_up_by_its_own_recorded_label_never_a_stale_one() {
    let mut run = run_resuming("req-2");
    let current = super::continuation_label(&run);
    assert!(current.ends_with(" resume req-2"), "{current}");
    // Recorded for this request: used as is, even after a rename.
    run.resume_tab_label = Some(current.clone());
    run.custom_name = Some("Renamed".into());
    assert_eq!(super::recorded_continuation_label(&run), current);
    // No recorded label (a resume from before labels were recorded): legacy.
    run.resume_tab_label = None;
    assert_eq!(
        super::recorded_continuation_label(&run),
        format!("codex {} resume req-2", run.id)
    );
    // The hub died after appending this resume but before recording its
    // label: the earlier resume's label must not bind the earlier tab.
    run.resume_tab_label = Some(format!("Agent 1 [{}] resume req-1", run.id));
    assert_eq!(
        super::recorded_continuation_label(&run),
        format!("codex {} resume req-2", run.id)
    );
}
#[test]
fn a_resume_label_is_never_taken_from_an_earlier_request_whose_id_ends_alike() {
    let with_earlier = |earlier: &str, current: &str| {
        let mut run = run_resuming(current);
        let mut attempt = run.continuations[0].clone();
        attempt.request_id = earlier.into();
        run.continuations.insert(0, attempt);
        run
    };
    let legacy =
        |run: &crate::state::Run, current: &str| format!("codex {} resume {current}", run.id);
    // The earlier request id contains the current one: its label also ends
    // with " resume 1", but it belongs to the earlier request.
    let mut run = with_earlier("a resume 1", "1");
    let stale = format!("{} resume a resume 1", super::launch_tab_label(&run));
    assert!(stale.ends_with(" resume 1"));
    run.resume_tab_label = Some(stale);
    assert_eq!(super::recorded_continuation_label(&run), legacy(&run, "1"));
    // The part before the request ends with an earlier request's marker.
    let mut run = with_earlier("7", "1");
    run.resume_tab_label = Some(format!(
        "{} resume 7 resume 1",
        super::launch_tab_label(&run)
    ));
    assert_eq!(super::recorded_continuation_label(&run), legacy(&run, "1"));
    // An id that is only a suffix of the earlier one does not match it.
    let mut run = with_earlier("req-1", "1");
    run.resume_tab_label = Some(format!("{} resume req-1", super::launch_tab_label(&run)));
    assert_eq!(super::recorded_continuation_label(&run), legacy(&run, "1"));
    // Nothing before the request is not a label this launch made.
    let mut run = with_earlier("req-1", "req-2");
    run.resume_tab_label = Some(" resume req-2".into());
    assert_eq!(
        super::recorded_continuation_label(&run),
        legacy(&run, "req-2")
    );
    // The exact label wins even when this request's id ends with an earlier one.
    let mut run = with_earlier("x", "y resume x");
    let exact = super::continuation_label(&run);
    run.resume_tab_label = Some(exact.clone());
    assert_eq!(super::recorded_continuation_label(&run), exact);
    // The exact label of this request is used, and so is a renamed one.
    let mut run = with_earlier("req-1", "req-2");
    let exact = super::continuation_label(&run);
    run.resume_tab_label = Some(exact.clone());
    assert_eq!(super::recorded_continuation_label(&run), exact);
    run.custom_name = Some("Renamed".into());
    assert_eq!(super::recorded_continuation_label(&run), exact);
    // Recorded for this request, then renamed: the old name still binds it.
    run.resume_tab_label = Some(format!("Old name [{}] resume req-2", run.id));
    assert_eq!(
        super::recorded_continuation_label(&run),
        format!("Old name [{}] resume req-2", run.id)
    );
}

#[test]
fn a_refused_resume_does_not_lend_the_restored_tab_its_suffix() {
    let mut run = run_resuming("req-1");
    run.status = RunStatus::Running;
    assert_eq!(
        super::continuation_label(&run),
        super::launch_tab_label(&run)
    );
    // An earlier confirmed resume still names the tab.
    let mut confirmed = run.continuations[0].clone();
    confirmed.request_id = "req-0".into();
    confirmed.confirmed_ms = Some(1);
    run.continuations.insert(0, confirmed);
    assert!(super::continuation_label(&run).ends_with(" resume req-0"));
}

#[tokio::test]
async fn pending_resume_keeps_batch_retry_retrieval_and_delivery_private() {
    use crate::state::{BatchAnswer, BatchQuestionInput, BatchSubmission};
    let dir = tempfile::tempdir().unwrap();
    let h = hub(dir.path());
    let (run_id, view) = {
        let mut s = h.store.lock().unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let run = s.create_run(&w.id, "claude", "/tmp", "none").unwrap();
        let view = s
            .ask_question_batch(
                &run.id,
                "original-batch",
                vec![
                    BatchQuestionInput {
                        text: "PRIVATE_PRIOR_QUESTION".into(),
                        choices: vec![],
                        recommendation: Some("PRIVATE_RECOMMENDATION".into()),
                    },
                    BatchQuestionInput {
                        text: "Still pending?".into(),
                        choices: vec![],
                        recommendation: None,
                    },
                ],
            )
            .unwrap();
        s.answer_question_batch(
            &view.batch.id,
            BatchSubmission {
                request_id: "owner-save".into(),
                version: 1,
                answers: vec![BatchAnswer {
                    question_id: view.questions[0].id.clone(),
                    answer: "PRIVATE_PRIOR_ANSWER".into(),
                    note: Some("PRIVATE_PRIOR_NOTE".into()),
                }],
                shared_note: Some("PRIVATE_PRIOR_SHARED".into()),
            },
        )
        .unwrap();
        let settings = crate::workflow::EffectiveLaunch {
            agent_kind: Default::default(),
            workstream_id: w.id,
            workflow_id: String::new(),
            workflow_revision: 0,
            workflow_name: String::new(),
            host: "local".into(),
            cwd: "/tmp".into(),
            cli: "claude".into(),
            model: None,
            instructions: String::new(),
            prompt: String::new(),
            final_prompt: String::new(),
        };
        s.update_run(&run.id, |r| {
            r.status = RunStatus::Launching;
            r.exited_ms = None;
            r.pane_id = Some("provisional-pane".into());
            r.terminal_id = Some("provisional-terminal".into());
            r.agent_session = Some("wrong-conversation".into());
            r.continuations.push(crate::continuation::Attempt {
                previous_status_parts: None,
                request_id: "resume".into(),
                result_run_id: run.id.clone(),
                at_ms: 1,
                preview: crate::continuation::Preview {
                    action: crate::continuation::Action::Resume,
                    run_id: run.id.clone(),
                    settings,
                    target: run.herdr_target.clone().unwrap(),
                    spoke_id: None,
                    exited_ms: Some(1),
                    native_session: None,
                    method: "synthetic pending binding".into(),
                },
                previous_pane: Some("original-pane".into()),
                previous_terminal: Some("original-terminal".into()),
                confirmed_ms: None,
                previous_completion_identity: None,
                previous_completion_outcome: None,
                previous_completed_ms: None,
                previous_reported_status: None,
                previous_reported_ms: None,
                observed_closed_ms: None,
            });
        })
        .unwrap();
        (run.id, view)
    };
    for status in [RunStatus::Launching, RunStatus::Unknown] {
        h.store
            .lock()
            .unwrap()
            .update_run(&run_id, |r| r.status = status)
            .unwrap();
        let before = h.store.lock().unwrap().data.clone();
        let requests = vec![
            // An exact ask retry can return old answers and receipts too.
            Request::AskQuestionBatch {
                run_id: run_id.clone(),
                request_id: "original-batch".into(),
                questions: view.batch.input.clone(),
            },
            Request::AskQuestionBatch {
                run_id: run_id.clone(),
                request_id: "late-new-batch".into(),
                questions: view.batch.input.clone(),
            },
            Request::GetQuestionBatch {
                run_id: run_id.clone(),
                batch_id: view.batch.id.clone(),
            },
            // Batch wakes deliberately reuse these existing per-question paths.
            Request::WaitAnswer {
                run_id: run_id.clone(),
                question_id: view.questions[0].id.clone(),
                wait_ms: 0,
            },
            Request::AckDelivery {
                run_id: run_id.clone(),
                question_id: view.questions[0].id.clone(),
            },
        ];
        for request in requests {
            let response = h.handle(request).await;
            assert!(
                matches!(&response, Response::Err { error, .. } if error.contains("Native resume identity is not yet verified"))
            );
            assert!(!serde_json::to_string(&response)
                .unwrap()
                .contains("PRIVATE_"));
            assert_eq!(
                h.store.lock().unwrap().data,
                before,
                "Unbound resume changed prior batch state"
            );
        }
    }
}

#[tokio::test]
async fn resume_tooltip_does_not_borrow_the_archive_refusal_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let run_id = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let settings = crate::workflow::EffectiveLaunch {
            agent_kind: crate::state::AgentKind::Review,
            workstream_id: ws.id.clone(),
            workflow_id: "w".into(),
            workflow_revision: 1,
            workflow_name: "W".into(),
            host: "local".into(),
            cwd: "/tmp".into(),
            cli: "claude".into(),
            model: None,
            instructions: String::new(),
            prompt: "task".into(),
            final_prompt: "task".into(),
        };
        let run = store
            .create_run_with_launch(&ws.id, "claude", "/tmp", "none", Some(settings))
            .unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.exited_ms = Some(10);
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("t".into());
                r.agent_session = Some("01234567-89ab-cdef-0123-456789abcdef".into());
            })
            .unwrap();
        run.id
    };
    let Response::Continuations { continuation, .. } =
        hub.handle(Request::Continuations { run_id }).await
    else {
        panic!("missing continuation view");
    };
    // Resume additionally needs a process-verified macOS native session, so
    // it can be refused for an unrelated reason here; neither may borrow the
    // archive prefix, and Launch again exercises the absence reason itself.
    assert!(!continuation.resume.reason.contains("Archive refused"));
    assert!(!continuation.launch_again.enabled);
    assert!(
        continuation
            .launch_again
            .reason
            .starts_with("Launch again unavailable: "),
        "{}",
        continuation.launch_again.reason
    );
    assert!(!continuation.launch_again.reason.contains("Archive refused"));
}

#[test]
fn a_refused_resume_fails_without_the_never_started_proof() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("state.json")).unwrap();
    let project = store.create_project("P").unwrap();
    let workstream = store.create_workstream(&project.id, "W").unwrap();
    let mut run = store
        .create_run(&workstream.id, "claude", "/tmp", "none")
        .unwrap();
    record_line_limit_refusal(&mut run, true, "canonical mode");
    assert_eq!(run.status, RunStatus::Failed);
    assert!(run.detail.starts_with("Resume refused"));
    assert!(!run.start_refused_before_input && !run.proven_never_started());
    record_line_limit_refusal(&mut run, false, "canonical mode");
    assert!(run.start_refused_before_input && run.proven_never_started());
}
