use super::*;
use crate::daemon::test_support::hub;

#[test]
fn reconnect_requires_successful_start_and_recorded_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("state.json")).unwrap();
    let p = store.create_project("P").unwrap();
    let w = store.create_workstream(&p.id, "W").unwrap();
    let mut run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    run.agent_session = None;
    let tab = NewTab {
        pane_id: "p".into(),
        terminal_id: Some("t".into()),
        tab_id: None,
    };
    let pane:Pane=serde_json::from_value(serde_json::json!({"pane_id":"p","terminal_id":"t","focused":false,"agent":"claude","agent_session":"recorded"})).unwrap();
    assert!(reconciled_session(
        &run,
        &tab,
        &Outcome::Unrecorded,
        std::slice::from_ref(&pane)
    )
    .is_none());
    assert!(
        reconciled_session(&run, &tab, &Outcome::Started, std::slice::from_ref(&pane)).is_none()
    );
    let failure = Outcome::Done(Err(HerdrError {
        kind: "unavailable".into(),
        message: "failed start".into(),
    }));
    assert!(reconciled_session(&run, &tab, &failure, std::slice::from_ref(&pane)).is_none());
    let start = Outcome::Done(Ok(serde_json::to_value(&pane).unwrap()));
    assert_eq!(
        reconciled_session(&run, &tab, &start, std::slice::from_ref(&pane)).as_deref(),
        Some("recorded")
    );
    let mut replacement = pane.clone();
    replacement.agent_session = Some("replacement".into());
    assert!(reconciled_session(&run, &tab, &start, &[replacement]).is_none());
    run.agent_session = Some("other pin".into());
    assert!(reconciled_session(&run, &tab, &start, &[pane]).is_none());
}

#[tokio::test]
async fn a_silent_remote_does_not_delay_another_hosts_agent_sync() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("ssh");
    let log = dir.path().join("calls");
    std::fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import json,sys,time
from pathlib import Path
target=sys.argv[-2]
for line in sys.stdin:
 request=json.loads(line)
 if target=='slow': time.sleep(10)
 with Path({log:?}).open('a') as out: out.write(target+' '+request['op']+'\n')
 if request['op']=='hello': data={{'protocol':{protocol},'spoke_id':'spoke','herdr_session':'demo','herdr_target':{{'backend':'tui','session':'demo','socket':None,'machine':None}}}}
 else: data={{'events':[],'answer_receipts':[],'next':None}}
 print(json.dumps({{'ok':True,'data':data}}),flush=True)
"#,
            log = log,
            protocol = crate::spoke::PROTOCOL
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut hub = hub(dir.path());
    for (id, target) in [("a-slow", "slow"), ("z-healthy", "healthy")] {
        {
            let mut store = hub.store.lock().unwrap();
            store.upsert_host(id, target).unwrap();
            store
                .data
                .hosts
                .iter_mut()
                .find(|host| host.id == id)
                .unwrap()
                .herdr_target = Some(crate::herdr::HerdrTarget::tui("demo"));
            store.save().unwrap();
        }
        let cfg = crate::host::RemoteConfig {
            id: id.into(),
            target: target.into(),
            ssh_bin: script.to_str().unwrap().into(),
            remote_drover: "unused".into(),
            spoke_socket: None,
        };
        Arc::get_mut(&mut hub)
            .unwrap()
            .remotes
            .get_mut()
            .unwrap()
            .insert(
                id.into(),
                Link::new(
                    cfg,
                    Some("spoke".into()),
                    None,
                    Box::new(|_| Ok(())),
                    Box::new(|_| Ok(())),
                ),
            );
    }
    let worker = tokio::spawn(monitor(hub.clone()));
    let result = // Slack for a loaded machine; a sequential monitor would need >10 s.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("healthy sync_agents")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    worker.abort();
    let _ = worker.await;
    assert!(result.is_ok(), "a silent host delayed healthy agent sync");
    {
        let mut store = hub.store.lock().unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        store
            .update_run(&run.id, |r| {
                r.host = "z-healthy".into();
                r.spoke_id = Some("spoke".into());
                r.status = RunStatus::Unknown;
            })
            .unwrap();
    }
    for _ in 0..5 {
        let healthy = hub.remotes.lock().unwrap()["z-healthy"].clone();
        hub.reconcile_host("z-healthy", &healthy).await;
    }
    assert_eq!(
        std::fs::read_to_string(&log)
            .unwrap()
            .matches("healthy outcome")
            .count(),
        1,
        "unchanged unknown runs must back off instead of repeating every scan"
    );
}

#[tokio::test]
async fn a_stalled_map_host_does_not_delay_another_hosts_poll() {
    for slow_host in ["a-slow-host", "z-slow-host"] {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let p = {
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
        for name in ["slow", "healthy"] {
            std::fs::create_dir_all(dir.path().join(name).join("issues")).unwrap();
            std::fs::write(dir.path().join(name).join("map.md"), "# Original\n").unwrap();
        }
        let first = hub
            .register_map(None, &p, "local", "slow/map.md", None)
            .await
            .unwrap();
        let second = hub
            .register_map(None, &p, "local", "healthy/map.md", None)
            .await
            .unwrap();
        // Different source hosts; the first observation is deliberately stalled.
        hub.store.lock().unwrap().data.planning.maps[0].source.host = slow_host.into();
        let gate = hub.observation_lock(&first.id);
        let held = gate.lock().await;
        let task = tokio::spawn(
            hub.clone()
                .run_source_sweep(SourceSweep::RefreshMaps, Duration::from_millis(40)),
        );
        for title in ["Updated", "Updated again"] {
            std::fs::write(dir.path().join("healthy/map.md"), format!("# {title}\n")).unwrap();
            let updated = tokio::time::timeout(Duration::from_secs(1), async {
                loop {
                    if hub
                        .store
                        .lock()
                        .unwrap()
                        .data
                        .planning
                        .maps
                        .iter()
                        .find(|m| m.id == second.id)
                        .unwrap()
                        .snapshot
                        .as_ref()
                        .unwrap()
                        .title
                        == title
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
            assert!(
                updated.is_ok(),
                "a stalled host delayed healthy map refresh {title:?}"
            );
        }
        task.abort();
        assert!(matches!(task.await, Err(error) if error.is_cancelled()));
        drop(held);
    }
}

#[tokio::test]
async fn remote_outage_attention_excludes_completed_and_archived_runs() {
    let gate = crate::state::TicketGate {
        gate: crate::state::TicketGateKind::Fix,
        round: 1,
        issues_found: 2,
    };
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let active = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Outage").unwrap();
        let ws = store.create_workstream(&project.id, "Runs").unwrap();
        store.upsert_host("remote", "example").unwrap();
        store.set_host_pin("remote", Some("spoke")).unwrap();
        store
            .set_host_status(
                "remote",
                &crate::host::LinkStatus {
                    herdr_target: None,
                    state: HostState::Unreachable,
                    detail: "offline".into(),
                    spoke_id: Some("spoke".into()),
                    herdr_session: Some("session".into()),
                    last_seen_ms: Some(1),
                    down_since_ms: Some(2),
                    outage: 1,
                    dismissed_outage: None,
                },
            )
            .unwrap();
        let mut active = String::new();
        for (completed, archived) in [(None, None), (Some(1), None), (None, Some(1))] {
            let run = store
                .create_run_on("remote", &ws.id, "claude", "/tmp", "session")
                .unwrap();
            store
                .update_run(&run.id, |run| {
                    run.spoke_id = Some("spoke".into());
                    run.status = RunStatus::Running;
                    run.completed_ms = completed;
                    run.archived_ms = archived;
                    run.ticket_gate = Some(gate);
                })
                .unwrap();
            if completed.is_none() && archived.is_none() {
                active = run.id;
            }
        }
        active
    };
    let Response::RunSummariesV1 { runs, .. } = hub
        .handle(Request::RunSummariesV1 {
            cursor: None,
            limit: None,
            filter: crate::run_list::RunFilter {
                attention: true,
                ..Default::default()
            },
        })
        .await
    else {
        panic!("missing summary page");
    };
    assert_eq!(
        runs.iter().map(|run| run.id.as_str()).collect::<Vec<_>>(),
        [active]
    );
    assert_eq!(
        runs[0].ticket_gate,
        Some(gate),
        "the map page re-reads its counts when this changes"
    );
}

#[tokio::test]
async fn attention_filter_includes_a_pending_native_request_like_the_needs_you_list() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let older = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let older = store.create_run(&ws.id, "claude", "/tmp", "none").unwrap();
        store
            .update_run(&older.id, |r| {
                r.status = RunStatus::Running;
                // Stored request no longer live-blocked (so no attention age),
                // still not dismissed: the UI lists it under Needs you.
                r.native_approval_pending = true;
            })
            .unwrap();
        for _ in 0..3 {
            store.create_run(&ws.id, "claude", "/tmp", "none").unwrap();
        }
        older.id
    };
    let Response::RunSummariesV1 { runs, total, .. } = hub
        .handle(Request::RunSummariesV1 {
            cursor: None,
            limit: Some(1),
            filter: crate::run_list::RunFilter {
                attention: true,
                ..Default::default()
            },
        })
        .await
    else {
        panic!("missing summary page");
    };
    assert!(runs[0].native_request_pending);
    assert_eq!(
        runs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        [older.as_str()]
    );
    assert_eq!(total, 1);
}

#[tokio::test]
async fn outage_summary_pages_reuse_the_monitored_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = hub(dir.path());
    {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Outage").unwrap();
        let workstream = store.create_workstream(&project.id, "Runs").unwrap();
        for _ in 0..2 {
            store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
        }
    }
    let Response::Panes {
        error: Some(error), ..
    } = hub.handle(Request::Panes).await
    else {
        panic!("missing monitored outage");
    };
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::new("/usr/bin/false", "none");
    let mut cursor = None;
    for _ in 0..2 {
        let Response::RunSummariesV1 {
            runs, next_cursor, ..
        } = hub
            .handle(Request::RunSummariesV1 {
                cursor,
                limit: Some(1),
                filter: Default::default(),
            })
            .await
        else {
            panic!("missing summary page");
        };
        assert!(
            runs[0].verification.reason.contains(&error.message),
            "{:?}",
            runs[0].verification
        );
        cursor = next_cursor;
    }
    assert!(cursor.is_none());
}

#[tokio::test]
async fn concurrent_pane_requests_share_slow_snapshots() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("herdr");
    let log = dir.path().join("snapshots");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\necho snapshot >> '{}'\nsleep 0.2\necho '{{\"panes\":[]}}'\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut hub = hub(dir.path());
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let hub = hub.clone();
        tasks.spawn(async move { hub.handle(Request::Panes).await });
    }
    // The snapshot count below pins sharing; the bound only
    // keeps a hung test from stalling the suite.
    tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(result) = tasks.join_next().await {
            assert!(matches!(
                result.unwrap(),
                Response::Panes {
                    panes: Some(_),
                    error: None,
                    ..
                }
            ));
        }
    })
    .await
    .expect("pane polls queued a separate slow snapshot per request");
    // The first request starts a read at once; the five behind it share the next.
    assert_eq!(std::fs::read_to_string(log).unwrap().lines().count(), 2);
}

#[tokio::test]
async fn a_pane_request_never_takes_a_read_that_started_before_it() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("herdr");
    let started = dir.path().join("started");
    let down = dir.path().join("down");
    std::fs::write(&bin, format!(
        "#!/bin/sh\nif [ -f '{down}' ]; then exit 1; fi\ntouch '{started}'\nsleep 0.5\nprintf '%s\\n' '{{\"panes\":[]}}'\n",
        down = down.display(),
        started = started.display()
    )).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut hub = hub(dir.path());
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");

    let earlier = tokio::spawn({
        let hub = hub.clone();
        async move { hub.handle(Request::Panes).await }
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        while !started.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    std::fs::write(&down, "").unwrap();

    assert!(matches!(
        hub.handle(Request::Panes).await,
        Response::Panes { error: Some(_), .. }
    ));
    assert!(matches!(
        earlier.await.unwrap(),
        Response::Panes { error: None, .. }
    ));
}

#[tokio::test]
async fn cancelled_pane_observer_leaves_waiters_a_fresh_snapshot() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("herdr");
    let started = dir.path().join("started");
    let release = dir.path().join("release");
    std::fs::write(&bin, format!(
        "#!/bin/sh\nif [ ! -f '{started}' ]; then touch '{started}'; while [ ! -f '{release}' ]; do sleep 0.02; done; fi\nprintf '%s\\n' '{{\"panes\":[]}}'\n",
        started = started.display(),
        release = release.display()
    )).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut hub = hub(dir.path());
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");

    let pane_request = || {
        let hub = hub.clone();
        async move { hub.handle(Request::Panes).await }
    };
    let earlier = tokio::spawn(pane_request());
    tokio::time::timeout(Duration::from_secs(30), async {
        while !started.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Both wait for the next read; the first of them is the one that would make it.
    let leader = tokio::spawn(pane_request());
    tokio::task::yield_now().await;
    let mut waiting = std::pin::pin!(pane_request());
    std::future::poll_fn(|cx| {
        assert!(std::future::Future::poll(waiting.as_mut(), cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    leader.abort();
    assert!(matches!(leader.await, Err(error) if error.is_cancelled()));
    std::fs::write(&release, "").unwrap();
    let response = tokio::time::timeout(Duration::from_secs(30), waiting)
        .await
        .unwrap();
    assert!(matches!(
        response,
        Response::Panes {
            panes: Some(_),
            error: None,
            outage: None,
            ..
        }
    ));
    earlier.await.unwrap();
}

#[tokio::test]
async fn every_report_in_one_spoke_sync_page_gets_its_own_ledger_event() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = hub(dir.path());
    let run = {
        let mut store = hub.store.lock().unwrap();
        store.upsert_host("linux", "linux").unwrap();
        let project = store.create_project("P").unwrap();
        let workstream = store.create_workstream(&project.id, "W").unwrap();
        let run = store
            .create_run_on("linux", &workstream.id, "claude", "/tmp", "demo")
            .unwrap();
        let target = Some(crate::herdr::HerdrTarget::tui("demo"));
        store
            .update_run(&run.id, |r| {
                r.spoke_id = Some("spoke".into());
                r.herdr_target = target.clone();
            })
            .unwrap();
        store.data.hosts[0].herdr_target = target;
        store.save().unwrap();
        run.id
    };
    let reports = [
        ("doing A", None),
        ("waiting", Some("needs a token")),
        ("doing C", None),
    ];
    let now = crate::state::now_ms();
    let events: Vec<_> = reports
        .iter()
        .zip(1..)
        .map(|((message, blocked), sequence)| {
            serde_json::json!({
                "sequence": sequence,
                "id": format!("event-{sequence}"),
                "run_id": run,
                "emitted_ms": now + sequence,
                "payload": {
                    "kind": "status",
                    "message": message,
                    "completed": false,
                    "parts": {"doing": message, "blocked": blocked},
                },
            })
        })
        .collect();
    let script = dir.path().join("ssh");
    crate::write_script(
        &script,
        &format!(
            r#"#!/usr/bin/env python3
import json,sys
for line in sys.stdin:
 request=json.loads(line)
 if request['op']=='hello': data={{'protocol':{protocol},'spoke_id':'spoke','herdr_session':'demo','herdr_target':{{'backend':'tui','session':'demo','socket':None,'machine':None}}}}
 else: data={{'events':json.loads('''{events}'''),'answer_receipts':[],'next':None}}
 print(json.dumps({{'ok':True,'data':data}}),flush=True)
"#,
            protocol = crate::spoke::PROTOCOL,
            events = serde_json::to_string(&events).unwrap(),
        ),
    );
    let link = Link::new(
        crate::host::RemoteConfig {
            id: "linux".into(),
            target: "linux".into(),
            ssh_bin: script.to_str().unwrap().into(),
            remote_drover: "unused".into(),
            spoke_socket: None,
        },
        Some("spoke".into()),
        None,
        Box::new(|_| Ok(())),
        Box::new(|_| Ok(())),
    );
    Arc::get_mut(&mut hub)
        .unwrap()
        .remotes
        .get_mut()
        .unwrap()
        .insert("linux".into(), link);

    let worker = tokio::spawn(monitor(hub.clone()));
    let synced = tokio::time::timeout(Duration::from_secs(30), async {
        while hub.store.lock().unwrap().data.runs[0]
            .reported_status
            .as_deref()
            != Some("doing C")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    worker.abort();
    let _ = worker.await;
    synced.expect("the spoke's page was not applied");

    let recorded: Vec<_> = hub
        .store
        .lock()
        .unwrap()
        .ledger_events()
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "status_reported")
        .map(|e| {
            let parts = e.status_parts.expect("every report carried parts");
            (parts.doing, parts.blocked)
        })
        .collect();
    let sent =
        reports.map(|(message, blocked)| (Some(message.to_string()), blocked.map(str::to_string)));
    assert_eq!(recorded, sent);
}

#[tokio::test]
async fn a_typed_answer_is_held_from_a_spoke_that_would_drop_it() {
    for (capabilities, sent) in [("", false), ("'own-words-answers'", true)] {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ssh");
        let log = dir.path().join("answers");
        crate::write_script(
            &script,
            &format!(
                r#"#!/usr/bin/env python3
import json,sys
for line in sys.stdin:
 request=json.loads(line)
 if request['op']=='hello': data={{'protocol':{protocol},'spoke_id':'spoke','herdr_session':'demo','herdr_target':{{'backend':'tui','session':'demo','socket':None,'machine':None}},'capabilities':[{capabilities}]}}
 else:
  with open({log:?},'a') as out: out.write(line)
  data={{'events':[],'answer_receipts':[],'next':None}}
 print(json.dumps({{'ok':True,'data':data}}),flush=True)
"#,
                protocol = crate::spoke::PROTOCOL,
                log = log,
            ),
        );
        let hub = hub(dir.path());
        let link = Link::new(
            crate::host::RemoteConfig {
                id: "linux".into(),
                target: "linux".into(),
                ssh_bin: script.to_str().unwrap().into(),
                remote_drover: "unused".into(),
                spoke_socket: None,
            },
            Some("spoke".into()),
            None,
            Box::new(|_| Ok(())),
            Box::new(|_| Ok(())),
        );
        hub.remotes
            .lock()
            .unwrap()
            .insert("linux".into(), link.clone());
        let target = crate::herdr::HerdrTarget::tui("demo");
        {
            let mut store = hub.store.lock().unwrap();
            store.upsert_host("linux", "linux").unwrap();
            store.data.hosts[0].herdr_target = Some(target.clone());
        }
        assert!(link.ping().await);
        let question = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let w = store.create_workstream(&p.id, "W").unwrap();
            let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
            store
                .update_run(&run.id, |r| {
                    r.host = "linux".into();
                    r.spoke_id = Some("spoke".into());
                    r.herdr_target = Some(target);
                })
                .unwrap();
            let question = store
                .ask_question(&run.id, "Ship it?", &["yes".into()])
                .unwrap();
            store
                .answer_question(&question.id, "after the release")
                .unwrap()
        };
        hub.sync_remote_host("linux", &link).await;
        let requests = std::fs::read_to_string(&log).unwrap();
        assert_eq!(requests.contains("after the release"), sent, "{requests}");
        // The wake loop's run-wide note must not erase the reason.
        hub.store
            .lock()
            .unwrap()
            .note_wake_wait(&question.run_id, None);
        let held = hub
            .store
            .lock()
            .unwrap()
            .question(&question.id)
            .cloned()
            .unwrap();
        assert_eq!(held.wake_wait.is_none(), sent);
    }
}
