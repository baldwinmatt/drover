use super::test_support::hub;
use super::*;
use crate::state::Priority;

#[tokio::test]
async fn local_agent_reports_cannot_supply_execution_host_file_observations() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let run = {
        let mut store = hub.store.lock().unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        store.create_run(&w.id, "claude", "/tmp", "none").unwrap()
    };
    let result = hub
        .handle(Request::ReportArtifact {
            declared_type: None,
            type_detection: None,
            run_id: run.id,
            report_id: "spoof".into(),
            reference: crate::artifacts::ArtifactReference::ExecutionFile {
                host: "local".into(),
                path: "/tmp/x".into(),
                resolved_path: Some("/nonexistent/other".into()),
                access: "Available (verified by Drover)".into(),
            },
            group: None,
            title: "Spoof".into(),
            handoff: false,
        })
        .await;
    assert!(
        matches!(result, Response::Err { .. }),
        "agent supplied an execution-host observation: {result:?}"
    );
    assert!(hub
        .store
        .lock()
        .unwrap()
        .data
        .artifact_data
        .artifacts
        .is_empty());
}

#[tokio::test]
async fn move_requests_reorder_within_a_bucket_and_overview_lists_by_rank() {
    use crate::state::Direction;
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let (a, b, c, w1, w2) = {
        let mut s = hub.store.lock().unwrap();
        let a = s.create_project("A").unwrap().id;
        let b = s.create_project("B").unwrap().id;
        let c = s.create_project("C").unwrap().id;
        s.set_project_priority(&c, Priority::Now).unwrap();
        let w1 = s.create_workstream(&a, "w1").unwrap().id;
        let w2 = s.create_workstream(&a, "w2").unwrap().id;
        (a, b, c, w1, w2)
    };
    let names = |r: Response| match r {
        Response::Overview {
            projects,
            workstreams,
            ..
        } => (
            projects.into_iter().map(|p| p.name).collect::<Vec<_>>(),
            workstreams.into_iter().map(|w| w.name).collect::<Vec<_>>(),
        ),
        other => panic!("not an overview: {other:?}"),
    };
    let (projects, workstreams) = names(hub.handle(Request::Overview).await);
    assert_eq!(projects, ["C", "A", "B"]);
    assert_eq!(workstreams, ["w1", "w2"]);
    let moved = hub
        .handle(Request::MoveProject {
            project_id: b.clone(),
            direction: Direction::Up,
        })
        .await;
    assert!(matches!(moved, Response::Project { ok: true, .. }));
    let moved = hub
        .handle(Request::MoveWorkstream {
            workstream_id: w2,
            direction: Direction::Up,
        })
        .await;
    assert!(matches!(moved, Response::Workstream { ok: true, .. }));
    let (projects, workstreams) = names(hub.handle(Request::Overview).await);
    assert_eq!(projects, ["C", "B", "A"]);
    assert_eq!(workstreams, ["w2", "w1"]);
    // The edge is a no-op success; a stranger is an error.
    let edge = hub
        .handle(Request::MoveProject {
            project_id: c,
            direction: Direction::Up,
        })
        .await;
    assert!(matches!(edge, Response::Project { ok: true, .. }));
    let unknown = hub
        .handle(Request::MoveWorkstream {
            workstream_id: "missing".into(),
            direction: Direction::Down,
        })
        .await;
    assert!(matches!(unknown, Response::Err { ok: false, .. }));
    let _ = (a, w1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_slow_history_scan_does_not_block_live_owner_requests() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let ws = {
        let mut store = hub.store.lock().unwrap();
        let p = store.create_project("P").unwrap();
        store.create_workstream(&p.id, "W").unwrap().id
    };
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let entered = Mutex::new(Some(entered));
    let blocked = gate.clone();
    hub.history_reader.lock().await.on_scan_for_test(move || {
        if let Some(entered) = entered.lock().unwrap().take() {
            entered.send(()).ok();
        }
        let (lock, notify) = &*blocked;
        drop(
            notify
                .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(3), |released| {
                    !*released
                })
                .unwrap(),
        );
    });
    let started = std::time::Instant::now();
    let reading = hub.clone();
    let history = tokio::spawn(async move {
        reading
            .handle(Request::WorkstreamHistory {
                workstream_id: ws,
                cursor: None,
                report_day: None,
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(1), waiting)
        .await
        .expect("history worker did not start")
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "history scan blocked the async runtime"
    );
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), hub.handle(Request::Overview))
            .await
            .unwrap(),
        Response::Overview { ok: true, .. }
    ));
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    assert!(matches!(
        history.await.unwrap(),
        Response::WorkstreamHistory { ok: true, .. }
    ));
}

#[tokio::test]
async fn rejected_map_requests_do_not_retain_observation_locks_or_accept_ambiguous_ids() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    for n in 0..100 {
        assert!(hub.refresh_map(&format!("missing_{n}")).await.is_err());
        assert!(hub
            .register_map(
                Some(format!("failed_{n}")),
                "missing-project",
                "local",
                "map.md",
                None
            )
            .await
            .is_err());
    }
    assert!(
        hub.source_observations.lock().unwrap().is_empty(),
        "refused map requests retained locks"
    );
    let project = {
        let mut s = hub.store.lock().unwrap();
        let p = s.create_project("P").unwrap();
        s.configure_project(
            &p.id,
            Some("local".into()),
            [("local".into(), dir.path().to_str().unwrap().into())].into(),
        )
        .unwrap();
        p.id
    };
    std::fs::create_dir(dir.path().join("issues")).unwrap();
    std::fs::write(dir.path().join("map.md"), "# Map\n").unwrap();
    assert!(hub
        .register_map(
            Some("ambiguous:id".into()),
            &project,
            "local",
            "map.md",
            None
        )
        .await
        .is_err());
    assert!(hub.store.lock().unwrap().data.planning.maps.is_empty());
}

#[tokio::test]
async fn overlapping_map_observations_are_ordered_without_blocking_other_maps_or_controls() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let (p, w) = {
        let mut s = hub.store.lock().unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        s.configure_project(
            &p.id,
            Some("local".into()),
            [("local".into(), dir.path().to_str().unwrap().into())].into(),
        )
        .unwrap();
        (p.id, w.id)
    };
    for name in ["first", "second"] {
        std::fs::create_dir_all(dir.path().join(name).join("issues")).unwrap();
        std::fs::write(dir.path().join(name).join("map.md"), "# Fixture\n").unwrap();
    }
    let first = hub
        .register_map(None, &p, "local", "first/map.md", Some(&w))
        .await
        .unwrap();
    let second = hub
        .register_map(None, &p, "local", "second/map.md", Some(&w))
        .await
        .unwrap();
    // Hold the same gate used by an in-flight source read through its observation.
    let gate = hub.observation_lock(&first.id);
    let in_flight = gate.lock().await;
    let old = crate::planning::execute_sync(crate::planning::SourceOperation::ReadMap {
        checkout: first.source.checkout.clone(),
        path: first.source.path.clone(),
    })
    .unwrap()
    .snapshot
    .unwrap();
    std::fs::write(
        dir.path().join("first/issues/01-ticket.md"),
        "# New ticket\nType: build\nStatus: open\n",
    )
    .unwrap();
    let task_hub = hub.clone();
    let id = first.id.clone();
    let mut queued = tokio::spawn(async move { task_hub.refresh_map(&id).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(250), &mut queued)
            .await
            .is_err(),
        "refresh bypassed the held observation"
    );
    tokio::time::timeout(Duration::from_secs(1), hub.refresh_map(&second.id))
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), hub.handle(Request::Overview))
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(1),
        hub.handle(Request::SetProjectPriority {
            project_id: p,
            priority: Priority::Now,
        }),
    )
    .await
    .unwrap();
    hub.store
        .lock()
        .unwrap()
        .observe_map(&first.id, &first.source, Ok(old))
        .unwrap();
    drop(in_flight);
    let fresh = queued.await.unwrap().unwrap();
    assert!(fresh.unavailable.is_none());
    assert_eq!(fresh.snapshot.as_ref().unwrap().tickets.len(), 1);
    assert!(fresh.retired_numbers.is_empty());
    assert!(hub
        .refresh_map(&first.id)
        .await
        .unwrap()
        .unavailable
        .is_none());
}

#[tokio::test]
async fn saved_answer_scan_shares_busy_snapshots_and_does_not_hold_owner_actions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("herdr");
    let calls = dir.path().join("calls");
    let release = dir.path().join("release");
    let entered = dir.path().join("entered");
    let mut hub = hub(dir.path());
    let mut panes = Vec::new();
    let mut first = String::new();
    {
        let mut s = hub.store.lock().unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        for n in 0..6 {
            let run = s.create_run(&w.id, "claude", "/tmp", "none").unwrap();
            if n == 0 {
                first = run.id.clone();
            }
            s.update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.agent_session = Some(format!("s{n}"));
                r.pane_id = Some(format!("p{n}"));
                r.terminal_id = Some(format!("t{n}"));
            })
            .unwrap();
            let q = s.ask_question(&run.id, "Question", &[]).unwrap();
            s.answer_question(&q.id, "Answer").unwrap();
            s.data
                .questions
                .iter_mut()
                .find(|q2| q2.id == q.id)
                .unwrap()
                .answered_ms = Some(0);
            if n >= 4 {
                s.update_run(&run.id, |r| r.status = RunStatus::Failed)
                    .unwrap();
            }
            panes.push(serde_json::json!({"pane_id":format!("p{n}"),"terminal_id":format!("t{n}"),"agent":"claude","agent_session":format!("s{n}"),"agent_status":"working"}));
        }
    }
    std::fs::write(&bin,format!("#!/bin/sh\necho snapshot >> '{}'\ntouch '{}'\nfor i in $(seq 1 200); do [ -e '{}' ] && break; sleep 0.01; done\nprintf '%s\\n' '{}'\n",calls.display(),entered.display(),release.display(),serde_json::json!({"panes":panes}))).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
    let worker = hub.clone();
    let task = tokio::spawn(async move {
        worker.wake_saved_answers().await;
    });
    tokio::time::timeout(Duration::from_secs(1), async {
        while !entered.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let action = tokio::time::timeout(
        Duration::from_millis(100),
        hub.decide_trust(&first, "expired-request", true),
    )
    .await;
    std::fs::write(&release, "").unwrap();
    task.await.unwrap();
    let count = std::fs::read_to_string(&calls).unwrap().lines().count();
    assert!(
        action.is_ok(),
        "busy wake scan held owner action; snapshot calls={count}"
    );
    assert!(action.unwrap().unwrap_err().to_string().contains("expired"));
    assert_eq!(
        count, 1,
        "busy and ineligible saved answers spawned redundant snapshots"
    );
    {
        let mut store = hub.store.lock().unwrap();
        let q = store.ask_question(&first, "Second question", &[]).unwrap();
        store.answer_question(&q.id, "Second answer").unwrap();
        store
            .data
            .questions
            .iter_mut()
            .find(|item| item.id == q.id)
            .unwrap()
            .answered_ms = Some(0);
    }
    panes[0]["agent_status"] = serde_json::json!("idle");
    std::fs::write(&bin,format!("#!/bin/sh\necho \"$3 $4\" >> '{}'\nif [ \"$3 $4\" = 'api snapshot' ]; then printf '%s\\n' '{}'; elif [ \"$3 $4\" = 'pane read' ]; then printf '%s\\n' '{rule}' '❯' '{rule}'; else echo '{{}}'; fi\n",calls.display(),serde_json::json!({"panes":panes}), rule = "─".repeat(20))).unwrap();
    hub.wake_saved_answers().await;
    assert_eq!(
        hub.store
            .lock()
            .unwrap()
            .data
            .questions
            .iter()
            .filter(|q| q.run_id == first && q.wake_outcome.is_some())
            .count(),
        1,
        "wake at most one saved question per run in one tick"
    );
    assert_eq!(
        std::fs::read_to_string(&calls)
            .unwrap()
            .matches("agent prompt")
            .count(),
        1
    );
}
