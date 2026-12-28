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
        .register_wait(waiter, WaitKind::RunFinished, Some(other), None, None)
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
            .register_wait(&waiter, WaitKind::Deadline, None, Some(60), Some(key))
            .unwrap()
    };
    let (due, cancelled) = (deadline("a"), deadline("b"));
    assert_eq!(deadline("a"), due);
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
    for _ in 0..MAX_OPEN_WAITS {
        store
            .register_wait(&waiter, WaitKind::Deadline, None, Some(60), None)
            .unwrap();
    }
    assert!(store
        .register_wait(&waiter, WaitKind::Deadline, None, Some(60), None)
        .is_err());
    assert!(store
        .register_wait(&waiter, WaitKind::Deadline, None, None, None)
        .is_err());
}
