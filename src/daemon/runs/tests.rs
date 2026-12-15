use crate::daemon::test_support::hub;
use crate::daemon::*;

#[tokio::test]
async fn a_transient_missing_snapshot_never_marks_a_live_run_exited() {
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
            })
            .unwrap();
        store.data.runs[0].clone()
    };
    let live: Pane = serde_json::from_value(serde_json::json!({"pane_id":"w1:p1","terminal_id":"original","agent":"claude","agent_session":"native","agent_status":"working","focused":false})).unwrap();
    let live = Ok(vec![live]);
    let gone: Result<Vec<Pane>, HerdrError> = Ok(Vec::new());
    let exited = |h: &Hub| h.recorded_run(&run.id).unwrap().exited_ms.is_some();
    let before = std::fs::read(dir.path().join("state.json")).ok();

    // Read-only GETs never write, however often the pane is missing.
    for _ in 0..3 {
        let _ = h.view(run.clone(), &gone).await;
    }
    assert!(!exited(&h));
    assert_eq!(std::fs::read(dir.path().join("state.json")).ok(), before);

    // A single missing snapshot is only pending. Even immediate repeats
    // (the same snapshot shared by overlapping requests) do not confirm.
    h.record_attention_observation(LOCAL_HOST, &gone);
    h.record_attention_observation(LOCAL_HOST, &gone);
    assert!(!exited(&h));

    // A recovered pane clears the pending absence, so the next miss is again a first.
    h.absences.with_gap_ms(0);
    h.record_attention_observation(LOCAL_HOST, &live);
    h.record_attention_observation(LOCAL_HOST, &gone);
    assert!(!exited(&h), "recovery must clear the pending absence");
    // An unreadable snapshot neither clears nor confirms.
    let unavailable = Err(HerdrError {
        kind: "unavailable".into(),
        message: "offline".into(),
    });
    h.record_attention_observation(LOCAL_HOST, &unavailable);
    assert!(!exited(&h));

    // Two consecutive absences, far enough apart, still record the exit.
    h.record_attention_observation(LOCAL_HOST, &gone);
    assert!(exited(&h));
}
