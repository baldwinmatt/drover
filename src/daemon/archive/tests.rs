use super::*;
use crate::daemon::test_support::{failed_map_run, hub, PromptRig};

#[tokio::test]
async fn scope_archive_admits_only_confirmed_nonlaunch_without_any_pane_identity() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = hub(dir.path());
    Arc::get_mut(&mut h).unwrap().herdr = HerdrClient::new(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/fake-herdr.sh")
            .to_str()
            .unwrap(),
        "demo",
    );
    let (scope, run_id) = {
        let mut s = h.store.lock().unwrap();
        s.data.local_herdr_target = Some(h.herdr.target());
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        s.update_run(&r.id, |r| r.status = RunStatus::Failed)
            .unwrap();
        (crate::lifecycle::Scope::Project(p.id), r.id)
    };
    let blockers = h.set_scope_archived(&scope, true, true).await.unwrap();
    assert_eq!(blockers.len(), 1);
    assert_eq!(blockers[0].run_id, run_id);
    assert!(h.store.lock().unwrap().data.runs[0].archived_ms.is_none());
    h.store
        .lock()
        .unwrap()
        .update_run(&run_id, |r| r.no_herdr_launch_attempt = true)
        .unwrap();
    assert!(h
        .set_scope_archived(&scope, true, true)
        .await
        .unwrap()
        .is_empty());
    assert!(h.store.lock().unwrap().data.runs[0].archived_ms.is_some());
    h.set_scope_archived(&scope, false, false).await.unwrap();
    {
        let mut s = h.store.lock().unwrap();
        s.update_run(&run_id, |r| {
            r.pane_id = Some("w1:p1".into());
            r.terminal_id = Some("term_a".into());
        })
        .unwrap();
    }
    assert!(!h
        .set_scope_archived(&scope, true, true)
        .await
        .unwrap()
        .is_empty());
    assert!(h.store.lock().unwrap().data.runs[0].archived_ms.is_none());
    {
        let mut s = h.store.lock().unwrap();
        s.update_run(&run_id, |r| {
            r.status = RunStatus::Unknown;
            r.pane_id = None;
            r.terminal_id = None;
        })
        .unwrap();
    }
    assert!(!h
        .set_scope_archived(&scope, true, true)
        .await
        .unwrap()
        .is_empty());
    assert!(h.store.lock().unwrap().data.runs[0].archived_ms.is_none());
}

#[tokio::test]
async fn archive_accepts_failed_launches_only_with_recorded_non_launch_evidence() {
    use crate::planning::SourceStage;
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let (failed, refused) = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Archive").unwrap();
        let workstream = store.create_workstream(&project.id, "Runs").unwrap();
        let mut create = |status, stage| {
            let run = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            store
                .update_run(&run.id, |r| {
                    r.status = status;
                    r.source_stage = stage;
                })
                .unwrap()
                .id
        };
        (
            create(RunStatus::Launching, Some(SourceStage::Claimed)),
            [
                create(RunStatus::Unknown, Some(SourceStage::Starting)),
                create(RunStatus::Launching, Some(SourceStage::Starting)),
                create(RunStatus::Failed, Some(SourceStage::Starting)),
                create(RunStatus::Failed, Some(SourceStage::Released)),
                create(RunStatus::Failed, None),
            ],
        )
    };
    hub.fail_before_source_launch(&failed, anyhow::anyhow!("Starting save failed"))
        .await
        .unwrap();
    for id in refused {
        assert!(hub.archive_run(&id, true).await.is_err());
    }
    assert!(hub
        .archive_run(&failed, false)
        .await
        .unwrap()
        .archived_ms
        .is_some());
}

#[tokio::test]
async fn archive_requires_proof_that_the_recorded_terminal_is_absent() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("herdr");
    std::fs::write(
        &bin,
        r#"#!/bin/sh
echo '{"panes":[{"pane_id":"w2:p2","terminal_id":"moved"}]}'
"#,
    )
    .unwrap();
    let mut hub = hub(dir.path());
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
    let (moved, legacy, absent) = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Archive").unwrap();
        let workstream = store.create_workstream(&project.id, "Runs").unwrap();
        let mut create = |pane: Option<&str>, terminal: Option<&str>| {
            let run = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            store
                .update_run(&run.id, |run| {
                    run.status = RunStatus::Running;
                    run.pane_id = pane.map(str::to_owned);
                    run.terminal_id = terminal.map(str::to_owned);
                })
                .unwrap()
                .id
        };
        (
            create(Some("w1:p1"), Some("moved")),
            create(Some("w1:p1"), None),
            create(None, Some("absent")),
        )
    };
    for (id, reason) in [
        (moved, "different pane ID"),
        (legacy, "no terminal was recorded"),
    ] {
        let error = hub.archive_run(&id, true).await.unwrap_err();
        assert!(error.to_string().contains(reason), "{error:#}");
        assert!(hub.recorded_run(&id).unwrap().archived_ms.is_none());
    }
    assert!(hub
        .archive_run(&absent, true)
        .await
        .unwrap()
        .archived_ms
        .is_some());
}

#[tokio::test]
async fn slow_archive_snapshot_does_not_block_pane_interactions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("herdr");
    let entered = dir.path().join("snapshot-started");
    std::fs::write(
        &bin,
        format!("#!/bin/sh\ntouch '{}'\nexec sleep 10\n", entered.display()),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut hub = hub(dir.path());
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
    let id = {
        let mut store = hub.store.lock().unwrap();
        let p = store.create_project("Archive").unwrap();
        let w = store.create_workstream(&p.id, "Runs").unwrap();
        let r = store.create_run(&w.id, "claude", "/tmp", "none").unwrap();
        store
            .update_run(&r.id, |r| {
                r.status = RunStatus::Running;
                r.terminal_id = Some("recorded".into());
            })
            .unwrap()
            .id
    };
    let archive = tokio::spawn({
        let hub = hub.clone();
        async move { hub.archive_run(&id, true).await }
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !entered.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let other = tokio::time::timeout(
        Duration::from_millis(500),
        hub.decide_trust("unrelated-run", "request", true),
    )
    .await;
    archive.abort();
    assert!(matches!(archive.await, Err(error) if error.is_cancelled()));
    assert!(
        matches!(other, Ok(Err(error)) if error.to_string().contains("unknown run")),
        "archive snapshot blocked the unrelated trust request"
    );
}

// ---- Archive of runs whose target cannot be verified (R12, synthetic) ----

fn mode_script(mode: &str) -> &'static str {
    match mode {
        "down" => {
            "echo '{\"id\":\"cli:api:snapshot\",\"error\":{\"code\":\"server_not_running\",\"message\":\"no herdr server is running\"}}' >&2; exit 1"
        }
        "other" => "echo '{\"error\":{\"code\":\"boom\",\"message\":\"x\"}}' >&2; exit 1",
        "live" => {
            "echo '{\"panes\":[{\"pane_id\":\"w1:p1\",\"terminal_id\":\"t-demo\",\"agent\":\"claude\"}]}'"
        }
        _ => "echo '{\"panes\":[]}'",
    }
}

/// A hub whose current target is `current`, with a fixture `herdr` that logs
/// every call and answers per session. The log is the proof of which calls ran.
fn stale_hub(
    dir: &Path,
    current: &str,
    demo: &str,
    default: &str,
) -> (Arc<Hub>, std::path::PathBuf) {
    let log = dir.join("calls.log");
    let bin = dir.join("herdr");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$2\" in\n drover-demo) {} ;;\n default) {} ;;\n *) echo '{{\"panes\":[]}}' ;;\nesac\n",
            log.display(),
            mode_script(demo),
            mode_script(default)
        ),
    )
    .unwrap();
    let mut hub = hub(dir);
    {
        let mut store = hub.store.lock().unwrap();
        store.data.local_herdr_target = Some(crate::herdr::HerdrTarget::tui(current));
        store.save().unwrap();
    }
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, current);
    (hub, log)
}

fn stale_run(hub: &Hub, session: &str) -> (String, String) {
    let mut store = hub.store.lock().unwrap();
    let project = store.create_project("Stale").unwrap();
    let workstream = store.create_workstream(&project.id, "Runs").unwrap();
    let run = store
        .create_run(&workstream.id, "claude", "/tmp", session)
        .unwrap();
    store
        .update_run(&run.id, |r| {
            r.status = RunStatus::Running;
            r.pane_id = Some("w1:p1".into());
            r.terminal_id = Some("t-demo".into());
        })
        .unwrap();
    (project.id, run.id)
}

fn calls(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Every logged call is a read-only `api snapshot`: no agent, pane, tab or
/// workspace call ever reaches either session. The recorded session is read once.
fn assert_only_recorded_snapshots(log: &Path) {
    assert_only_snapshots(log);
    let recorded = calls(log)
        .iter()
        .filter(|c| c.starts_with("--session drover-demo"))
        .count();
    assert!(recorded <= 1, "{:?}", calls(log));
}

#[tokio::test]
async fn stale_target_refuses_with_one_specific_blocker_and_never_calls_herdr() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, log) = stale_hub(dir.path(), "default", "down", "live");
    let (project, run) = stale_run(&hub, "drover-demo");
    let error = hub.archive_run(&run, true).await.unwrap_err().to_string();
    assert!(error.contains("Archive unverified"), "{error}");
    assert!(
        error.contains("drover-demo") && error.contains("default"),
        "{error}"
    );
    let workstream = hub.store.lock().unwrap().data.workstreams[0].id.clone();
    for scope in [
        crate::lifecycle::Scope::Workstream(workstream),
        crate::lifecycle::Scope::Project(project),
    ] {
        let blockers = hub.set_scope_archived(&scope, true, true).await.unwrap();
        assert_eq!(blockers.len(), 1, "{blockers:?}");
        assert_eq!(blockers[0].run_id, run);
        assert!(blockers[0].reason.contains("drover-demo"), "{blockers:?}");
        assert!(
            blockers[0].reason.contains("Archive unverified"),
            "{blockers:?}"
        );
    }
    // The replacement session reports a pane with the same IDs: it is only read.
    assert_only_snapshots(&log);
    assert!(!calls(&log).iter().any(|c| c.contains("drover-demo")));
    let view = hub
        .view(hub.recorded_run(&run).unwrap(), &Ok(Vec::new()))
        .await;
    let stale = view.stale.expect("stale notice without a failed attempt");
    assert_eq!(stale.kind, StaleKind::TargetChanged);
    assert_eq!(stale.recorded_session, "drover-demo");
    assert_eq!(stale.current_target, "default");
}

#[tokio::test]
async fn archive_unverified_changes_records_only_and_reads_only_the_recorded_session() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, log) = stale_hub(dir.path(), "default", "down", "live");
    let (_, run) = stale_run(&hub, "drover-demo");
    let question = {
        let mut store = hub.store.lock().unwrap();
        let q = store.ask_question(&run, "keep?", &[]).unwrap();
        store.data.questions.iter_mut().for_each(|q| {
            q.status = QuestionStatus::Delivered;
        });
        q.id
    };
    let before = hub.recorded_run(&run).unwrap();
    let archived = hub.archive_run_unverified(&run).await.unwrap();
    assert!(archived.archived_ms.is_some());
    let mut unchanged = archived.clone();
    unchanged.archived_ms = None;
    assert_eq!(unchanged, before, "only the archive stamp changes");
    {
        let store = hub.store.lock().unwrap();
        let mark = &store.data.unverified_archives[&run];
        assert_eq!(mark.kind, "target_changed");
        assert_eq!(mark.recorded_session, "drover-demo");
        assert_eq!(mark.current_target, "default");
        assert_eq!(mark.probe, "recorded session not running");
        assert!(!archived.claim_abandoned);
        assert!(store.question(&question).is_some());
    }
    assert_only_recorded_snapshots(&log);
    assert_eq!(
        calls(&log)
            .iter()
            .filter(|c| c.starts_with("--session drover-demo"))
            .count(),
        1
    );
    // Restore re-imposes the blocker and keeps the unverified warning.
    let restored = hub
        .store
        .lock()
        .unwrap()
        .set_run_archived(&run, false, false)
        .unwrap();
    assert!(restored.archived_ms.is_none());
    let view = hub.view(restored, &Ok(Vec::new())).await;
    assert!(view.stale.is_some(), "blocker returns after Restore");
    assert_eq!(
        view.unverified_archive.unwrap().recorded_session,
        "drover-demo"
    );
    assert!(hub.archive_run(&run, true).await.is_err());
}

#[tokio::test]
async fn archive_unverified_never_applies_when_a_live_matching_pane_is_seen() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, log) = stale_hub(dir.path(), "default", "live", "live");
    let (project, run) = stale_run(&hub, "drover-demo");
    let error = hub
        .archive_run_unverified(&run)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("live pane"), "{error}");
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    let blockers = hub
        .set_scope_archived_with(&crate::lifecycle::Scope::Project(project), true, true, true)
        .await
        .unwrap();
    assert_eq!(blockers.len(), 1, "{blockers:?}");
    assert!(blockers[0].reason.contains("live pane"), "{blockers:?}");
    assert!(hub
        .store
        .lock()
        .unwrap()
        .data
        .unverified_archives
        .is_empty());
    assert_only_snapshots(&log);
}

#[tokio::test]
async fn a_current_but_unreachable_session_is_archived_only_for_server_not_running() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "down", "down");
    let (_, run) = stale_run(&hub, "default");
    let archived = hub.archive_run_unverified(&run).await.unwrap();
    assert!(archived.archived_ms.is_some());
    {
        let store = hub.store.lock().unwrap();
        let mark = &store.data.unverified_archives[&run];
        assert_eq!(mark.kind, "session_unreachable");
        assert_eq!(mark.recorded_session, "default");
    }
    // Any other Herdr failure stays unknown: no acknowledgement covers it.
    let other = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(other.path(), "default", "down", "other");
    let (_, run) = stale_run(&hub, "default");
    let error = hub
        .archive_run_unverified(&run)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("state is unknown"), "{error}");
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
}

#[tokio::test]
async fn remote_run_with_a_gone_spoke_is_archived_without_any_call() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, log) = stale_hub(dir.path(), "default", "live", "live");
    let (_, run) = stale_run(&hub, "drover-demo");
    hub.store
        .lock()
        .unwrap()
        .update_run(&run, |r| {
            r.host = "mac-mini".into();
            r.spoke_id = Some("spoke-old".into());
        })
        .unwrap();
    let view = hub
        .view(hub.recorded_run(&run).unwrap(), &Ok(Vec::new()))
        .await;
    let stale = view.stale.unwrap();
    assert_eq!(stale.kind, StaleKind::SpokeUnreachable);
    assert_eq!(stale.probe, "not checked: spoke unreachable");
    let archived = hub.archive_run_unverified(&run).await.unwrap();
    assert!(archived.archived_ms.is_some());
    let store = hub.store.lock().unwrap();
    assert_eq!(
        store.data.unverified_archives[&run].probe,
        "not checked: spoke unreachable"
    );
    drop(store);
    assert!(
        calls(&log).is_empty(),
        "no local or remote call: {:?}",
        calls(&log)
    );
}

#[tokio::test]
async fn scope_archive_unverified_archives_stale_runs_but_a_live_run_still_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, log) = stale_hub(dir.path(), "default", "down", "live");
    let (project, stale) = stale_run(&hub, "drover-demo");
    let ws = hub.recorded_run(&stale).unwrap().workstream_id;
    let live = {
        let mut store = hub.store.lock().unwrap();
        let run = store.create_run(&ws, "claude", "/tmp", "default").unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("t-demo".into());
            })
            .unwrap()
            .id
    };
    let scope = crate::lifecycle::Scope::Project(project);
    let blockers = hub
        .set_scope_archived_with(&scope, true, true, true)
        .await
        .unwrap();
    assert_eq!(blockers.len(), 1, "{blockers:?}");
    assert_eq!(blockers[0].run_id, live);
    assert!(hub.recorded_run(&stale).unwrap().archived_ms.is_none());
    // Without the live pane the whole scope archives, and the mark survives.
    hub.store
        .lock()
        .unwrap()
        .update_run(&live, |r| r.terminal_id = Some("t-other".into()))
        .unwrap();
    let std::result::Result::Ok(blockers) =
        hub.set_scope_archived_with(&scope, true, true, true).await
    else {
        panic!("scope archive failed")
    };
    // A different terminal in the current session is not this run's pane, but
    // still unreconciled: it keeps blocking, so nothing is archived yet.
    assert_eq!(blockers.len(), 1, "{blockers:?}");
    hub.store
        .lock()
        .unwrap()
        .update_run(&live, |r| {
            r.pane_id = None;
            r.terminal_id = Some("absent".into());
        })
        .unwrap();
    let blockers = hub
        .set_scope_archived_with(&scope, true, true, true)
        .await
        .unwrap();
    assert!(blockers.is_empty(), "{blockers:?}");
    let store = hub.store.lock().unwrap();
    assert!(store.data.unverified_archives.contains_key(&stale));
    assert!(!store.data.unverified_archives.contains_key(&live));
    assert!(store.data.runs.iter().all(|r| r.archived_ms.is_some()));
    drop(store);
    assert_only_snapshots(&log);
}

fn assert_only_snapshots(log: &Path) {
    for call in calls(log) {
        assert!(
            call == "--session drover-demo api snapshot"
                || call == "--session default api snapshot",
            "{call}"
        );
    }
}

#[tokio::test]
async fn an_acknowledgement_never_covers_open_questions() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "down", "live");
    let (project, run) = stale_run(&hub, "drover-demo");
    hub.store
        .lock()
        .unwrap()
        .ask_question(&run, "still open?", &[])
        .unwrap();
    assert!(hub.archive_run_unverified(&run).await.is_err());
    let blockers = hub
        .set_scope_archived_with(&crate::lifecycle::Scope::Project(project), true, true, true)
        .await
        .unwrap();
    assert!(!blockers.is_empty());
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
}

#[tokio::test]
async fn deleting_an_unverified_archived_scope_lists_what_needs_separate_handling() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, log) = stale_hub(dir.path(), "default", "down", "live");
    let run = failed_map_run(&hub, "local");
    hub.store
        .lock()
        .unwrap()
        .update_run(&run, |r| {
            r.status = RunStatus::Running;
            r.herdr_target = Some(crate::herdr::HerdrTarget::tui("drover-demo"));
            r.herdr_session = "drover-demo".into();
            r.pane_id = Some("w1:p1".into());
            r.terminal_id = Some("t-demo".into());
        })
        .unwrap();
    let project = hub.store.lock().unwrap().data.projects[0].id.clone();
    let target = crate::deletion::Target::Project(project.clone());
    // Archive first, then delete: a stale scope cannot be deleted directly.
    assert!(hub.preview_deletion(&target).await.is_err());
    let blockers = hub
        .set_scope_archived_with(&crate::lifecycle::Scope::Project(project), true, true, true)
        .await
        .unwrap();
    assert!(blockers.is_empty(), "{blockers:?}");
    let preview = hub.preview_deletion(&target).await.unwrap();
    assert_eq!(preview.unverified_runs.len(), 1);
    assert_eq!(preview.unverified_runs[0].recorded_session, "drover-demo");
    assert_eq!(
        preview.held_claims.len(),
        1,
        "ticket claims are kept and listed"
    );
    assert_eq!(preview.held_claims[0].ticket, 1);
    hub.delete_records(&preview, &preview.confirmation)
        .await
        .unwrap();
    let store = hub.store.lock().unwrap();
    assert!(store.data.runs.is_empty() && store.data.unverified_archives.is_empty());
    drop(store);
    assert_only_snapshots(&log);
}

#[tokio::test]
async fn the_ledger_records_sessions_and_probe_but_no_pane_contents() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "down", "live");
    let (_, run) = stale_run(&hub, "drover-demo");
    let before = hub.store.lock().unwrap().data.clone();
    hub.archive_run_unverified(&run).await.unwrap();
    let after = hub.store.lock().unwrap().data.clone();
    let events = crate::ledger::changes(&before, &after);
    let event = events
        .iter()
        .find(|e| e.kind == "run_archived_unverified")
        .expect("unverified archive event");
    let outcome = event.outcome.as_deref().unwrap();
    assert!(
        outcome.contains("drover-demo") && outcome.contains("default"),
        "{outcome}"
    );
    assert!(
        outcome.contains("recorded session not running"),
        "{outcome}"
    );
    assert!(!events.iter().any(|e| e.kind == "run_archived"));
}

fn remote_link(hub: &Hub, id: &str, state: crate::host::HostState, target: Option<&str>) {
    let cfg = crate::host::RemoteConfig {
        id: id.into(),
        target: "unused".into(),
        ssh_bin: "/nonexistent".into(),
        remote_drover: "unused".into(),
        spoke_socket: None,
    };
    let status = crate::host::LinkStatus {
        herdr_target: target.map(HerdrTarget::tui),
        state,
        detail: String::new(),
        spoke_id: Some("spoke-old".into()),
        herdr_session: target.map(str::to_owned),
        last_seen_ms: Some(1),
        down_since_ms: None,
        outage: 0,
        dismissed_outage: None,
    };
    hub.remotes.lock().unwrap().insert(
        id.into(),
        Link::new(
            cfg,
            Some("spoke-old".into()),
            Some(status),
            Box::new(|_| Ok(())),
            Box::new(|_| Ok(())),
        ),
    );
}

fn remote_stale_run(hub: &Hub) -> String {
    let (_, run) = stale_run(hub, "drover-demo");
    hub.store
        .lock()
        .unwrap()
        .update_run(&run, |r| {
            r.host = "mac-mini".into();
            r.spoke_id = Some("spoke-old".into());
        })
        .unwrap();
    run
}

#[tokio::test]
async fn the_scope_acknowledgement_covers_only_stale_runs_not_gone_unfinished_ones() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "down", "empty");
    let (project, stale) = stale_run(&hub, "drover-demo");
    let ws = hub.recorded_run(&stale).unwrap().workstream_id;
    // Verified gone in the current session, but never reported completion.
    let gone = {
        let mut store = hub.store.lock().unwrap();
        let run = store.create_run(&ws, "claude", "/tmp", "default").unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.pane_id = Some("w9:p9".into());
                r.terminal_id = Some("gone".into());
            })
            .unwrap()
            .id
    };
    let scope = crate::lifecycle::Scope::Project(project);
    // The acknowledgement alone leaves the ordinary run's own guard in place.
    let blockers = hub
        .set_scope_archived_with(&scope, true, false, true)
        .await
        .unwrap();
    assert_eq!(blockers.len(), 1, "{blockers:?}");
    assert_eq!(blockers[0].run_id, gone);
    assert!(hub.recorded_run(&stale).unwrap().archived_ms.is_none());
    // With the owner's separate Archive anyway both archive; only the stale run is marked.
    let blockers = hub
        .set_scope_archived_with(&scope, true, true, true)
        .await
        .unwrap();
    assert!(blockers.is_empty(), "{blockers:?}");
    let store = hub.store.lock().unwrap();
    assert!(store.data.unverified_archives.contains_key(&stale));
    assert!(!store.data.unverified_archives.contains_key(&gone));
}

#[tokio::test]
async fn a_recorded_session_error_other_than_server_not_running_blocks_unverified_archive() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "other", "empty");
    let (project, run) = stale_run(&hub, "drover-demo");
    let error = hub.archive_run_unverified(&run).await.unwrap_err();
    assert!(error.to_string().contains("could not be read"), "{error:#}");
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    let blockers = hub
        .set_scope_archived_with(&crate::lifecycle::Scope::Project(project), true, true, true)
        .await
        .unwrap();
    assert_eq!(blockers.len(), 1, "{blockers:?}");
    assert!(hub
        .store
        .lock()
        .unwrap()
        .data
        .unverified_archives
        .is_empty());
}

#[tokio::test]
async fn only_a_gone_or_rebound_spoke_or_a_changed_connected_target_allows_remote_unverified_archive(
) {
    use crate::host::HostState::{Connected, Connecting};
    let dir = tempfile::tempdir().unwrap();
    let (hub, log) = stale_hub(dir.path(), "default", "live", "live");
    let run = remote_stale_run(&hub);
    // A momentary disconnect of the pinned spoke is not a gone spoke.
    remote_link(&hub, "mac-mini", Connecting, Some("drover-demo"));
    assert!(hub.archive_run_unverified(&run).await.is_err());
    // A connected spoke with no reported target proves nothing.
    remote_link(&hub, "mac-mini", Connected, None);
    assert!(hub.archive_run_unverified(&run).await.is_err());
    // A connected spoke on the same target is verifiable, not stale.
    remote_link(&hub, "mac-mini", Connected, Some("drover-demo"));
    assert!(hub.archive_run_unverified(&run).await.is_err());
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    // A connected spoke now on another target is a changed target.
    remote_link(&hub, "mac-mini", Connected, Some("other-session"));
    let archived = hub.archive_run_unverified(&run).await.unwrap();
    assert!(archived.archived_ms.is_some());
    assert!(calls(&log).is_empty(), "no remote or local call");
}

#[tokio::test]
async fn routes_that_could_reach_a_stale_run_never_address_the_replacement_session_pane() {
    // The replacement session `default` shows a pane with the stale run's IDs.
    let dir = tempfile::tempdir().unwrap();
    let (hub, log) = stale_hub(dir.path(), "default", "down", "live");
    let (_, run) = stale_run(&hub, "drover-demo");
    let question = hub
        .store
        .lock()
        .unwrap()
        .ask_question(&run, "open?", &[])
        .unwrap()
        .id;
    assert!(hub.focus(&run).await.is_err());
    assert!(hub.archive_run(&run, true).await.is_err());
    assert!(hub.dismiss_question(&question).await.is_err());
    let controls = hub.run_controls(&run).await;
    assert!(controls.map_or(true, |c| !c.exit.enabled && !c.interrupt.enabled));
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    // Nothing but read-only snapshots ran: no agent, pane, tab or workspace call.
    assert_only_snapshots(&log);
    assert!(
        !calls(&log).iter().any(|c| c.contains("drover-demo")),
        "the recorded session is only read when the owner archives unverified"
    );
}

#[tokio::test]
async fn deleting_an_unverified_archived_scope_needs_its_own_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "down", "empty");
    let (project, run) = stale_run(&hub, "drover-demo");
    let scope = crate::lifecycle::Scope::Project(project.clone());
    assert!(hub
        .set_scope_archived_with(&scope, true, true, true)
        .await
        .unwrap()
        .is_empty());
    let preview = hub
        .preview_deletion(&crate::deletion::Target::Project(project))
        .await
        .unwrap();
    assert!(hub.delete_records(&preview, "wrong").await.is_err());
    assert!(hub.recorded_run(&run).is_ok(), "nothing was deleted");
    hub.delete_records(&preview, &preview.confirmation)
        .await
        .unwrap();
    assert!(hub.recorded_run(&run).is_err());
}

#[tokio::test]
async fn a_verified_exit_closes_the_pane_once_then_archives_the_run() {
    let rig = PromptRig::new("idle");
    rig.confirm_exit();
    rig.hub.finish_exits().await;
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    assert_eq!(rig.closes(), 1);
    assert_eq!(
        run.exit_closure.as_ref().unwrap().pane,
        crate::state::PaneClose::Closed
    );
    assert!(run.archived_ms.is_some(), "archived after the pane closed");
    rig.hub.finish_exits().await;
    assert_eq!(rig.closes(), 1, "a pane is never closed twice");
}

#[tokio::test]
async fn a_verified_exit_cancels_a_pending_auto_close_grace() {
    let rig = PromptRig::new("idle");
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&rig.run, |r| {
            r.auto_close.phase = crate::auto_close::Phase::Grace;
            r.auto_close.started_ms = Some(1);
            r.auto_close.deadline_ms = Some(61_000);
            r.auto_close.request_id = Some("auto_x".into());
        })
        .unwrap();
    rig.confirm_exit();
    rig.hub.finish_exits().await;
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    assert_eq!(run.auto_close.phase, crate::auto_close::Phase::NotClosed);
    assert!(run.auto_close.deadline_ms.is_none());
    assert!(run.auto_close.request_id.is_none());
}

#[tokio::test]
async fn an_unverified_exit_never_closes_a_pane() {
    let rig = PromptRig::new("idle");
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&rig.run, |r| {
            r.control_actions.push(crate::run_controls::Attempt {
                request_id: "exit-1".into(),
                action: crate::run_controls::Action::Exit,
                identity: crate::run_controls::Identity::of(r, "v".into()),
                method: "/exit".into(),
                outcome: crate::run_controls::Outcome::Submitted,
                at_ms: 1,
                detail: "submitted".into(),
                owner_confirmed_running_ms: None,
                observed_absent_ms: None,
            });
        })
        .unwrap();
    rig.hub.finish_exits().await;
    assert_eq!(rig.closes(), 0);
    assert!(rig
        .hub
        .recorded_run(&rig.run)
        .unwrap()
        .exit_closure
        .is_none());
}

#[tokio::test]
async fn a_failed_pane_close_is_journaled_never_retried_and_keeps_the_run_closed() {
    let rig = PromptRig::new("idle");
    rig.confirm_exit();
    rig.fail_sends();
    rig.hub.finish_exits().await;
    rig.hub.finish_exits().await;
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    assert_eq!(rig.closes(), 1, "no retry");
    let closure = run.exit_closure.clone().unwrap();
    assert_eq!(closure.pane, crate::state::PaneClose::Failed);
    assert!(closure.archive_blocked.unwrap().contains("Pane still open"));
    assert!(run.archived_ms.is_none());
    assert!(run.closed_by_exit());
}

#[tokio::test]
async fn an_archive_blocker_leaves_the_exited_run_unarchived_with_its_reason() {
    let rig = PromptRig::new("idle");
    rig.confirm_exit();
    rig.hub
        .store
        .lock()
        .unwrap()
        .ask_question(&rig.run, "Which?", &[])
        .unwrap();
    rig.hub.finish_exits().await;
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    assert_eq!(rig.closes(), 1, "the pane still closes");
    assert!(run.archived_ms.is_none());
    let closure = run.exit_closure.unwrap();
    assert_eq!(closure.pane, crate::state::PaneClose::Closed);
    assert!(closure.archive_blocked.unwrap().contains("questions"));
}

#[tokio::test]
async fn an_archived_unverified_run_stays_archived_and_loses_its_unverified_mark() {
    let rig = PromptRig::new("idle");
    rig.hub
        .store
        .lock()
        .unwrap()
        .set_run_archived_unverified(
            &rig.run,
            true,
            true,
            Some(crate::state::UnverifiedArchive {
                kind: "target_changed".into(),
                recorded_session: "x".into(),
                current_target: "y".into(),
                probe: "z".into(),
                at_ms: 1,
            }),
        )
        .unwrap();
    rig.confirm_exit();
    rig.hub.finish_exits().await;
    let store = rig.hub.store.lock().unwrap();
    assert_eq!(rig.closes(), 1);
    assert!(store.data.runs[0].archived_ms.is_some());
    assert!(store.data.unverified_archives.is_empty());
}

#[tokio::test]
async fn a_failed_attention_save_is_still_reflected_in_the_view() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let run = {
        let mut store = hub.store.lock().unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        let r = store.create_run(&w.id, "claude", "/tmp", "none").unwrap();
        store
            .update_run(&r.id, |r| {
                r.launch_prompt_outcome = Some(InputOutcome::DeliveryUnknown)
            })
            .unwrap()
    };
    // A directory where the temp file belongs fails the write for every
    // uid, root included (chmod is ignored by root).
    std::fs::create_dir(dir.path().join("state.json.tmp")).unwrap();
    let view = hub.view(run, &Ok(Vec::new())).await;
    assert!(
        view.run.attention_since_ms.is_some(),
        "attention state must not depend on a successful save"
    );
}

#[tokio::test]
async fn background_attention_stays_in_the_queue_when_saving_fails() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("herdr");
    let frame = serde_json::json!({"panes": [{
        "pane_id": "w1:p1",
        "terminal_id": "recorded",
        "agent": "claude",
        "agent_session": "recorded-session",
        "agent_status": "blocked",
    }]});
    std::fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' '{frame}'\n")).unwrap();
    let mut hub = hub(dir.path());
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&script, "none");
    let (older, newer) = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Queue").unwrap();
        let workstream = store.create_workstream(&project.id, "Runs").unwrap();
        let older = store
            .create_run(&workstream.id, "claude", "/tmp", "none")
            .unwrap();
        store
            .update_run(&older.id, |run| {
                run.status = RunStatus::Running;
                run.pane_id = Some("w1:p1".into());
                run.terminal_id = Some("recorded".into());
                run.agent_session = Some("recorded-session".into());
                run.created_ms = 1;
            })
            .unwrap();
        let newer = store
            .create_run(&workstream.id, "claude", "/tmp", "none")
            .unwrap();
        (older.id, newer.id)
    };
    let fetch = |attention| {
        hub.handle(Request::RunSummariesV1 {
            cursor: None,
            limit: Some(1),
            filter: crate::run_list::RunFilter {
                attention,
                ..Default::default()
            },
        })
    };
    let Response::RunSummariesV1 { runs, .. } = Box::pin(fetch(false)).await else {
        panic!("missing recent page");
    };
    assert_eq!(runs[0].id, newer);
    let previous = std::fs::read(dir.path().join("state.json")).unwrap();
    std::fs::create_dir(dir.path().join("state.json.tmp")).unwrap();
    let snapshot = hub.host_panes(LOCAL_HOST).await;
    assert!(snapshot.is_ok());
    hub.record_attention_observation(LOCAL_HOST, &snapshot);
    let since = hub
        .recorded_run(&older)
        .unwrap()
        .attention_since_ms
        .expect("background observation retains queue age before a detail read");
    tokio::time::sleep(Duration::from_millis(5)).await;
    hub.record_attention_observation(LOCAL_HOST, &snapshot);
    let Response::RunSummariesV1 { runs, .. } = Box::pin(fetch(true)).await else {
        panic!("missing attention page");
    };
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, older);
    assert_eq!(runs[0].attention_since_ms, Some(since));
    assert_eq!(
        std::fs::read(dir.path().join("state.json")).unwrap(),
        previous
    );
}

#[tokio::test]
async fn never_started_archive_waits_for_the_ticket_claim_release() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let id = failed_map_run(&hub, "offline-host");
    let error = hub.archive_run(&id, false).await.unwrap_err().to_string();
    assert!(error.contains("claim"), "{error}");
    assert!(hub.recorded_run(&id).unwrap().archived_ms.is_none());
}
