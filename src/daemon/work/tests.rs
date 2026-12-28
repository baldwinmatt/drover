use super::*;
use crate::daemon::test_support::PromptRig;

fn second_run(rig: &PromptRig) -> String {
    let mut store = rig.hub.store.lock().unwrap();
    let workstream = store.data.workstreams[0].id.clone();
    store
        .create_run(&workstream, "codex", "/tmp", "none")
        .unwrap()
        .id
}

#[tokio::test]
async fn the_answer_names_the_other_run_with_its_pane_state_and_report() {
    let rig = PromptRig::new("working");
    let asker = second_run(&rig);
    rig.hub
        .work(&rig.run, "o/r", Some("fix"), None, WorkIntent::Claim)
        .await
        .unwrap();
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&rig.run, |r| r.reported_status = Some("Fixing CI".into()))
        .unwrap();

    let report = rig
        .hub
        .work(&asker, "o/r", Some("fix"), None, WorkIntent::Claim)
        .await
        .unwrap();
    assert!(report.claimed_by_you);
    let [other] = report.others.as_slice() else {
        panic!("expected one other run: {report:?}");
    };
    assert_eq!(other.run_id, rig.run);
    assert_eq!(other.state, "working");
    assert_eq!(other.status.as_deref(), Some("Fixing CI"));
    assert_eq!(other.project.as_deref(), Some("P"));
}

#[tokio::test]
async fn an_unverified_pane_is_unknown_and_nobody_is_qualified() {
    let rig = PromptRig::new("working");
    let asker = second_run(&rig);
    rig.hub
        .work(&asker, "o/r", None, Some(3), WorkIntent::Claim)
        .await
        .unwrap();
    let seen = rig
        .hub
        .work(&rig.run, "o/r", None, Some(3), WorkIntent::Check)
        .await
        .unwrap();
    assert_eq!(seen.others[0].state, "unknown");

    let alone = rig
        .hub
        .work(&asker, "o/r", None, Some(3), WorkIntent::Check)
        .await
        .unwrap();
    assert!(alone.others.is_empty());
    assert_eq!(alone.notes, [NOBODY, UNLINKED]);
}
