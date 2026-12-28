use super::*;

fn runs() -> (tempfile::TempDir, Store, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("state.json")).unwrap();
    let project = store.create_project("P").unwrap();
    let workstream = store.create_workstream(&project.id, "W").unwrap();
    let mut run = || {
        store
            .create_run(&workstream.id, "claude", "/tmp", "none")
            .unwrap()
            .id
    };
    let (waiter, other) = (run(), run());
    (dir, store, waiter, other)
}

fn wait_for(store: &mut Store, waiter: &str, other: &str) -> WaitReceipt {
    store
        .register_wait(
            waiter,
            WaitTarget::RunFinished {
                run_id: other.into(),
            },
            None,
            None,
        )
        .unwrap()
}

#[test]
fn a_finished_run_wakes_its_waiter_exactly_once_across_a_restart() {
    let (dir, mut store, waiter, other) = runs();
    let receipt = wait_for(&mut store, &waiter, &other);
    assert_eq!(wait_for(&mut store, &waiter, &other), receipt);
    store.settle_waits().unwrap();
    assert!(store.data.deliveries.is_empty());

    store.update_run(&other, |r| r.exited_ms = Some(1)).unwrap();
    let mut store = Store::open(dir.path().join("state.json")).unwrap();
    store.settle_waits().unwrap();
    store.settle_waits().unwrap();
    let mut store = Store::open(dir.path().join("state.json")).unwrap();
    store.settle_waits().unwrap();
    let [wake] = store.data.deliveries.as_slice() else {
        panic!("one wake: {:?}", store.data.deliveries);
    };
    assert_eq!(wake.origin, DeliveryOrigin::Event);
    assert_eq!(Some(&wake.request_id), receipt.wait_id.as_ref());
    assert!(wake.content.contains("no owner authority"));
    assert!(wake.content.contains("exited"), "{}", wake.content);

    let after = wait_for(&mut store, &waiter, &other);
    assert!(!after.waiting && after.wait_id.is_none());
}

#[test]
fn a_deadline_wakes_and_a_cancelled_or_orphaned_wait_does_not() {
    let (_dir, mut store, waiter, other) = runs();
    let mut deadline = |key| {
        store
            .register_wait(&waiter, WaitTarget::Deadline, Some(60), Some(key))
            .unwrap()
    };
    let due = deadline("a");
    assert_eq!(deadline("a"), due);
    assert_eq!(deadline("retried"), due);
    let cancelled = store
        .register_wait(&waiter, WaitTarget::Deadline, Some(90), None)
        .unwrap();
    store
        .cancel_wait(&waiter, cancelled.wait_id.as_deref().unwrap())
        .unwrap();
    for wait in &mut store.data.waits {
        wait.deadline_ms = 0;
    }
    store.settle_waits().unwrap();
    assert_eq!(store.data.deliveries.len(), 1);
    assert_eq!(
        Some(&store.data.deliveries[0].request_id),
        due.wait_id.as_ref()
    );

    wait_for(&mut store, &other, &waiter);
    store.update_run(&other, |r| r.exited_ms = Some(1)).unwrap();
    store.settle_waits().unwrap();
    assert!(store.data.waits.iter().all(|w| w.closed_ms.is_some()));
    assert_eq!(store.data.deliveries.len(), 1);
}

#[test]
fn a_run_holds_at_most_five_open_waits() {
    let (_dir, mut store, waiter, _) = runs();
    for seconds in 0..MAX_OPEN_WAITS as u64 {
        store
            .register_wait(&waiter, WaitTarget::Deadline, Some(60 + seconds), None)
            .unwrap();
    }
    assert!(store
        .register_wait(&waiter, WaitTarget::Deadline, Some(600), None)
        .is_err());
    assert!(store
        .register_wait(&waiter, WaitTarget::Deadline, None, None)
        .is_err());
}

#[test]
fn a_notice_that_was_certainly_not_typed_is_queued_again_under_a_new_id() {
    let (_dir, mut store, waiter, _) = runs();
    store
        .register_wait(&waiter, WaitTarget::Deadline, Some(60), None)
        .unwrap();
    store.data.waits[0].deadline_ms = 0;
    store.settle_waits().unwrap();
    let first = store.data.deliveries[0].request_id.clone();
    store.claim_delivery(&waiter, &first).unwrap();
    store
        .settle_delivery(&waiter, &first, DeliveryState::Failed, "Nothing was sent")
        .unwrap();
    store.settle_waits().unwrap();
    assert_eq!(store.data.deliveries[0].state, DeliveryState::Failed);
    assert_eq!(store.data.pending_waits(&waiter).count(), 1);

    store.data.deliveries[0].updated_ms = 0;
    store.settle_waits().unwrap();
    let [notice] = store.data.deliveries.as_slice() else {
        panic!("one notice: {:?}", store.data.deliveries);
    };
    assert_eq!(notice.state, DeliveryState::Queued);
    assert_ne!(notice.request_id, first);
}

#[test]
fn a_run_that_reported_completion_while_waiting_has_not_finished() {
    let (_dir, mut store, waiter, other) = runs();
    store
        .register_wait(&other, WaitTarget::Deadline, Some(60), None)
        .unwrap();
    store
        .update_run(&other, |r| r.completed_ms = Some(1))
        .unwrap();
    assert!(wait_for(&mut store, &waiter, &other).waiting);
}

fn observed(state: &str, failing: &[&str], pending: &[&str], passed: &[&str]) -> PullObservation {
    let checks = |names: &[&str]| {
        names
            .iter()
            .map(|name| serde_json::json!({"context": name, "app_id": null}))
            .collect::<Vec<_>>()
    };
    serde_json::from_value(serde_json::json!({
        "state": state, "author": "a", "head_sha": "abc", "requested_reviewers": [],
        "changes_requested_reviews": [], "required_checks_known": true,
        "failing_required_checks": checks(failing),
        "pending_required_checks": checks(pending),
        "observable_required_checks": checks(&[passed, failing].concat()),
    }))
    .unwrap()
}

#[test]
fn a_pull_request_wait_needs_an_observed_pull_request_with_required_checks() {
    let (_dir, mut store, waiter, _) = runs();
    let target = WaitTarget::PullRequestChecks {
        repository: "Example/Repo".into(),
        pull_request: 7,
    };
    let register = |store: &mut Store| store.register_wait(&waiter, target.clone(), None, None);
    assert!(register(&mut store).is_err());

    let id = store
        .ensure_artifact(
            crate::artifacts::ArtifactReference::Url {
                url: "https://github.com/example/repo/pull/7".into(),
            },
            None,
            "PR",
        )
        .unwrap();
    let project = store.data.projects[0].id.clone();
    store
        .attach_record(
            &id,
            crate::artifacts::AttachmentScope::Project(project),
            "test",
        )
        .unwrap();
    let artifact = &mut store.data.artifact_data.artifacts[0];
    artifact.github = Some(observed("open", &[], &[], &[]));
    assert!(register(&mut store).is_err(), "no required checks");
    store.data.artifact_data.artifacts[0].github = Some(observed("open", &[], &["ci"], &[]));
    assert!(register(&mut store).unwrap().waiting);

    let polled = now_ms();
    let poll = |pull| [("example/repo".to_string(), 7, pull)];
    store
        .settle_pull_waits(&poll(observed("open", &[], &[], &["ci"])), 0)
        .unwrap();
    store
        .settle_pull_waits(&poll(observed("open", &[], &["ci"], &[])), polled)
        .unwrap();
    assert!(store.data.deliveries.is_empty());
    for _ in 0..2 {
        store
            .settle_pull_waits(&poll(observed("open", &["ci"], &[], &[])), polled)
            .unwrap();
    }
    assert_eq!(store.data.deliveries.len(), 1);
    assert!(store.data.deliveries[0]
        .content
        .contains("example/repo#7 has a failed required check"));

    store.data.artifact_data.artifacts[0].github = Some(observed("merged", &[], &[], &[]));
    let merged = register(&mut store).unwrap();
    assert!(!merged.waiting && merged.detail.contains("was merged"));
}
