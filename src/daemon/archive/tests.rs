use super::*;
use crate::daemon::test_support::{failed_map_run, hub, PromptRig};
use crate::lifecycle::ArchiveWarning;

/// Archive without confirming anything: what the owner would be shown. If there is
/// nothing to confirm the run is archived, as it would be in the product.
async fn listed(hub: &Hub, id: &str) -> Vec<ArchiveWarning> {
    match hub.archive_run(id, &[]).await.unwrap() {
        ArchiveOutcome::NeedsAcknowledgement(warnings) => warnings,
        ArchiveOutcome::Archived(_) => Vec::new(),
    }
}

fn keys(warnings: &[ArchiveWarning]) -> Vec<String> {
    warnings.iter().map(|w| w.key.clone()).collect()
}

fn codes(warnings: &[ArchiveWarning]) -> Vec<&str> {
    warnings.iter().map(|w| w.code.as_str()).collect()
}

/// List, then confirm every listed warning in the same action.
async fn archive_confirmed(hub: &Hub, id: &str) -> Run {
    let warnings = listed(hub, id).await;
    match hub.archive_run(id, &keys(&warnings)).await.unwrap() {
        ArchiveOutcome::Archived(run) => *run,
        ArchiveOutcome::NeedsAcknowledgement(w) => panic!("still unconfirmed: {w:?}"),
    }
}

async fn scope_list(hub: &Hub, scope: &crate::lifecycle::Scope) -> Vec<ArchiveWarning> {
    match hub.set_scope_archived_with(scope, true, &[]).await.unwrap() {
        ScopeOutcome::NeedsAcknowledgement(w) => w,
        ScopeOutcome::Done => Vec::new(),
    }
}

async fn scope_confirm(hub: &Hub, scope: &crate::lifecycle::Scope) {
    let warnings = scope_list(hub, scope).await;
    match hub
        .set_scope_archived_with(scope, true, &keys(&warnings))
        .await
        .unwrap()
    {
        ScopeOutcome::Done => {}
        _ => panic!("scope archive did not complete"),
    }
}

fn fake_herdr() -> HerdrClient {
    HerdrClient::new(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/fake-herdr.sh")
            .to_str()
            .unwrap(),
        "demo",
    )
}

#[tokio::test]
async fn a_failed_launch_without_evidence_is_listed_then_archived_in_one_confirmed_action() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = hub(dir.path());
    Arc::get_mut(&mut h).unwrap().herdr = fake_herdr();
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
    let warnings = scope_list(&h, &scope).await;
    assert!(
        codes(&warnings).contains(&"launch_unproven"),
        "{warnings:?}"
    );
    assert!(warnings.iter().all(|w| w.run_id == run_id));
    assert!(h.store.lock().unwrap().data.runs[0].archived_ms.is_none());
    scope_confirm(&h, &scope).await;
    assert!(h.store.lock().unwrap().data.runs[0].archived_ms.is_some());
    let overrides = h.store.lock().unwrap().data.unverified_archives[&run_id].clone();
    assert!(overrides.codes.contains(&"launch_unproven".to_string()));
    // Restore, then a proven non-launch needs no confirmation at all.
    h.set_scope_archived_with(&scope, false, &[]).await.unwrap();
    h.store
        .lock()
        .unwrap()
        .update_run(&run_id, |r| r.no_herdr_launch_attempt = true)
        .unwrap();
    assert!(scope_list(&h, &scope).await.is_empty());
    assert!(h.store.lock().unwrap().data.runs[0].archived_ms.is_some());
    h.set_scope_archived_with(&scope, false, &[]).await.unwrap();
    // A recorded pane makes it a live-pane question again, still a warning.
    h.store
        .lock()
        .unwrap()
        .update_run(&run_id, |r| {
            r.pane_id = Some("w1:p1".into());
            r.terminal_id = Some("term_a".into());
        })
        .unwrap();
    assert!(!scope_list(&h, &scope).await.is_empty());
    assert!(h.store.lock().unwrap().data.runs[0].archived_ms.is_none());
}

#[tokio::test]
async fn archive_lists_unproven_launches_and_archives_proven_ones_directly() {
    use crate::planning::SourceStage;
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let (failed, unproven) = {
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
    for id in unproven {
        let warnings = listed(&hub, &id).await;
        assert!(
            codes(&warnings).contains(&"launch_unproven"),
            "{warnings:?}"
        );
        assert!(hub.recorded_run(&id).unwrap().archived_ms.is_none());
        assert!(archive_confirmed(&hub, &id).await.archived_ms.is_some());
    }
    let ArchiveOutcome::Archived(run) = hub.archive_run(&failed, &[]).await.unwrap() else {
        panic!("a proven non-launch needs no confirmation")
    };
    assert!(run.archived_ms.is_some());
    assert!(!hub
        .store
        .lock()
        .unwrap()
        .data
        .unverified_archives
        .contains_key(&failed));
}

#[tokio::test]
async fn a_pane_that_cannot_be_matched_is_a_warning_not_a_refusal() {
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
    for (id, code) in [
        (&moved, "pane_identity_unclear"),
        (&legacy, "launch_unproven"),
        (&absent, "unfinished"),
    ] {
        let warnings = listed(&hub, id).await;
        assert!(codes(&warnings).contains(&code), "{id}: {warnings:?}");
        assert!(hub.recorded_run(id).unwrap().archived_ms.is_none());
        assert!(archive_confirmed(&hub, id).await.archived_ms.is_some());
    }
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
        async move { hub.archive_run(&id, &[]).await.map(|_| ()) }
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
/// workspace call ever reaches either session. The recorded session is read once per attempt (list, then confirm).
fn assert_only_recorded_snapshots(log: &Path) {
    assert_only_snapshots(log);
    let recorded = calls(log)
        .iter()
        .filter(|c| c.starts_with("--session drover-demo"))
        .count();
    assert!(recorded <= 2, "{:?}", calls(log));
}

#[tokio::test]
async fn a_stale_target_is_listed_with_its_evidence_and_only_snapshots_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, log) = stale_hub(dir.path(), "default", "down", "live");
    let (project, run) = stale_run(&hub, "drover-demo");
    let warnings = listed(&hub, &run).await;
    let stale = warnings
        .iter()
        .find(|w| w.code == "target_changed")
        .unwrap();
    assert!(
        stale.detail.contains("drover-demo") && stale.detail.contains("default"),
        "{stale:?}"
    );
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    let workstream = hub.store.lock().unwrap().data.workstreams[0].id.clone();
    for scope in [
        crate::lifecycle::Scope::Workstream(workstream),
        crate::lifecycle::Scope::Project(project),
    ] {
        let listed = scope_list(&hub, &scope).await;
        assert!(codes(&listed).contains(&"target_changed"), "{listed:?}");
        assert!(listed.iter().all(|w| w.run_id == run));
    }
    // The replacement session reports a pane with the same IDs: it is only read.
    assert_only_snapshots(&log);
    let view = hub
        .view(hub.recorded_run(&run).unwrap(), &Ok(Vec::new()))
        .await;
    let stale = view.stale.expect("stale notice without a failed attempt");
    assert_eq!(stale.kind, StaleKind::TargetChanged);
    assert_eq!(stale.recorded_session, "drover-demo");
    assert_eq!(stale.current_target, "default");
}

#[tokio::test]
async fn an_unverified_archive_changes_records_only_and_reads_only_the_recorded_session() {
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
    let archived = archive_confirmed(&hub, &run).await;
    assert!(archived.archived_ms.is_some());
    let mut unchanged = archived.clone();
    unchanged.archived_ms = None;
    assert_eq!(unchanged, before, "only the archive stamp changes");
    {
        let store = hub.store.lock().unwrap();
        let mark = &store.data.unverified_archives[&run];
        assert_eq!(mark.kind, "target_changed");
        assert!(mark.codes.contains(&"target_changed".to_string()));
        assert_eq!(mark.recorded_session, "drover-demo");
        assert_eq!(mark.current_target, "default");
        assert_eq!(mark.probe, "recorded session not running");
        assert!(!archived.claim_abandoned);
        assert!(store.question(&question).is_some());
    }
    assert_only_recorded_snapshots(&log);
    // Restore brings the warning back: the stale notice returns, the override
    // record stays, and archiving again lists the warning again.
    let restored = hub
        .store
        .lock()
        .unwrap()
        .set_run_archived(&run, false, None)
        .unwrap();
    assert!(restored.archived_ms.is_none());
    let view = hub.view(restored, &Ok(Vec::new())).await;
    assert!(view.stale.is_some(), "warning returns after Restore");
    assert_eq!(
        view.unverified_archive.unwrap().recorded_session,
        "drover-demo"
    );
    assert!(codes(&listed(&hub, &run).await).contains(&"target_changed"));
}

#[tokio::test]
async fn a_live_pane_is_a_warning_and_archive_never_touches_it() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, log) = stale_hub(dir.path(), "default", "live", "live");
    let (project, run) = stale_run(&hub, "drover-demo");
    let warnings = listed(&hub, &run).await;
    assert!(codes(&warnings).contains(&"live_pane"), "{warnings:?}");
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    let scope = crate::lifecycle::Scope::Project(project);
    assert!(codes(&scope_list(&hub, &scope).await).contains(&"live_pane"));
    scope_confirm(&hub, &scope).await;
    let store = hub.store.lock().unwrap();
    assert!(store.data.unverified_archives[&run]
        .codes
        .contains(&"live_pane".to_string()));
    drop(store);
    assert_only_snapshots(&log);
}

#[tokio::test]
async fn an_unreachable_session_or_unreadable_host_is_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "down", "down");
    let (_, run) = stale_run(&hub, "default");
    let archived = archive_confirmed(&hub, &run).await;
    assert!(archived.archived_ms.is_some());
    {
        let store = hub.store.lock().unwrap();
        let mark = &store.data.unverified_archives[&run];
        assert_eq!(mark.kind, "session_unreachable");
        assert_eq!(mark.recorded_session, "default");
    }
    // Any other Herdr failure is also listed, under its own code.
    let other = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(other.path(), "default", "down", "other");
    let (_, run) = stale_run(&hub, "default");
    let warnings = listed(&hub, &run).await;
    assert!(
        codes(&warnings).contains(&"host_unreachable"),
        "{warnings:?}"
    );
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    assert!(archive_confirmed(&hub, &run).await.archived_ms.is_some());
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
    let archived = archive_confirmed(&hub, &run).await;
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
async fn a_warning_that_appears_after_the_preview_is_listed_again_for_a_run_and_a_scope() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "down", "empty");
    let (project, run) = stale_run(&hub, "default");
    hub.store
        .lock()
        .unwrap()
        .ask_question(&run, "first?", &[])
        .unwrap();
    let seen = listed(&hub, &run).await;
    let scope = crate::lifecycle::Scope::Project(project);
    let scope_seen = scope_list(&hub, &scope).await;
    assert!(
        seen.iter().any(|w| w.key.contains("open_question:1#")),
        "{seen:?}"
    );
    // The agent asks again after the owner saw "1 open question".
    hub.store
        .lock()
        .unwrap()
        .ask_question(&run, "second?", &[])
        .unwrap();
    let ArchiveOutcome::NeedsAcknowledgement(now) =
        hub.archive_run(&run, &keys(&seen)).await.unwrap()
    else {
        panic!("a changed count must not be covered by the old confirmation")
    };
    assert!(
        now.iter().any(|w| w.key.contains("open_question:2#")),
        "{now:?}"
    );
    assert!(matches!(
        hub.set_scope_archived_with(&scope, true, &keys(&scope_seen))
            .await
            .unwrap(),
        ScopeOutcome::NeedsAcknowledgement(_)
    ));
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    // Confirming what is listed now archives.
    assert!(archive_confirmed(&hub, &run).await.archived_ms.is_some());
}

#[tokio::test]
async fn a_run_that_changes_between_the_host_read_and_the_lock_is_listed_again() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "down", "empty");
    let (project, run) = stale_run(&hub, "default");
    let scope = crate::lifecycle::Scope::Project(project);
    let read = hub.store.lock().unwrap().data.scope_runs(&scope).unwrap();
    let mut findings = BTreeMap::new();
    findings.insert(run.clone(), hub.native_findings(&read[0]).await);
    // The pane is rebound after the host read, before the commit.
    hub.store
        .lock()
        .unwrap()
        .update_run(&run, |r| r.terminal_id = Some("rebound".into()))
        .unwrap();
    let ScopeOutcome::NeedsAcknowledgement(warnings) = hub
        .commit_scope_archive(&scope, true, &[], read.clone(), findings)
        .unwrap()
    else {
        panic!("a changed run must be listed")
    };
    assert!(
        codes(&warnings).contains(&"host_unreachable"),
        "{warnings:?}"
    );
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    // Even a confirmation of that list cannot reuse the stale read for the run.
    let mut findings = BTreeMap::new();
    findings.insert(run.clone(), Vec::new());
    assert!(matches!(
        hub.commit_scope_archive(&scope, true, &[], read, findings)
            .unwrap(),
        ScopeOutcome::NeedsAcknowledgement(_)
    ));
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
}

#[tokio::test]
async fn a_confirmation_key_binds_to_the_detail_text() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let (_, id) = stale_run(&hub, "none");
    let run = hub.recorded_run(&id).unwrap();
    let a = ArchiveWarning::new(&run, "map_claim", "claims ticket 1");
    let b = ArchiveWarning::new(&run, "map_claim", "claims ticket 2");
    assert_ne!(a.key, b.key, "a changed detail is a different confirmation");
    assert_eq!(
        a.key,
        ArchiveWarning::new(&run, "map_claim", "claims ticket 1").key
    );
    assert_ne!(a.clone().counted(1).key, a.counted(2).key);
}

#[tokio::test]
async fn a_changed_recorded_host_is_a_warning_never_a_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "down", "empty");
    let (project, run) = stale_run(&hub, "default");
    hub.store
        .lock()
        .unwrap()
        .update_run(&run, |r| {
            r.herdr_target = None;
            r.completed_ms = Some(1);
        })
        .unwrap();
    let warnings = listed(&hub, &run).await;
    assert_eq!(codes(&warnings), ["host_unreachable"], "{warnings:?}");
    let scope = crate::lifecycle::Scope::Project(project);
    assert_eq!(codes(&scope_list(&hub, &scope).await), ["host_unreachable"]);
    assert!(archive_confirmed(&hub, &run).await.archived_ms.is_some());
}

#[tokio::test]
async fn a_scope_archive_is_atomic_and_every_warning_must_be_confirmed() {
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
    let warnings = scope_list(&hub, &scope).await;
    assert!(warnings.iter().any(|w| w.run_id == stale));
    assert!(warnings.iter().any(|w| w.run_id == live));
    // Confirming only one run's warnings archives nothing.
    let only_stale: Vec<String> = warnings
        .iter()
        .filter(|w| w.run_id == stale)
        .map(|w| w.key.clone())
        .collect();
    assert!(matches!(
        hub.set_scope_archived_with(&scope, true, &only_stale)
            .await
            .unwrap(),
        ScopeOutcome::NeedsAcknowledgement(_)
    ));
    assert!(hub
        .store
        .lock()
        .unwrap()
        .data
        .runs
        .iter()
        .all(|r| r.archived_ms.is_none()));
    // Confirming the whole list archives the whole scope at once.
    assert!(matches!(
        hub.set_scope_archived_with(&scope, true, &keys(&warnings))
            .await
            .unwrap(),
        ScopeOutcome::Done
    ));
    let store = hub.store.lock().unwrap();
    assert!(store.data.runs.iter().all(|r| r.archived_ms.is_some()));
    assert!(store.data.unverified_archives.contains_key(&stale));
    assert!(store.data.unverified_archives.contains_key(&live));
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
    scope_confirm(&hub, &crate::lifecycle::Scope::Project(project)).await;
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
async fn the_ledger_records_every_override_by_fixed_code_and_no_pane_contents() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "down", "live");
    let (_, run) = stale_run(&hub, "drover-demo");
    hub.store
        .lock()
        .unwrap()
        .ask_question(&run, "SECRET-QUESTION-TEXT?", &[])
        .unwrap();
    let before = hub.store.lock().unwrap().data.clone();
    archive_confirmed(&hub, &run).await;
    let after = hub.store.lock().unwrap().data.clone();
    let events = crate::ledger::changes(&before, &after);
    let event = events
        .iter()
        .find(|e| e.kind == "run_archived_unverified")
        .expect("override archive event");
    let outcome = event.outcome.as_deref().unwrap();
    for code in ["target_changed", "open_question", "unfinished"] {
        assert!(outcome.contains(code), "{outcome}");
    }
    assert!(
        outcome.contains("drover-demo") && outcome.contains("default"),
        "{outcome}"
    );
    assert!(!outcome.contains("SECRET"), "{outcome}");
    assert!(!events.iter().any(|e| e.kind == "run_archived"));
    // A run with only a recorded-state override still records its code.
    let dir2 = tempfile::tempdir().unwrap();
    let rig = PromptRig::new("idle");
    let _ = dir2;
    let before = rig.hub.store.lock().unwrap().data.clone();
    archive_confirmed(&rig.hub, &rig.run).await;
    let after = rig.hub.store.lock().unwrap().data.clone();
    let events = crate::ledger::changes(&before, &after);
    let outcome = events
        .iter()
        .find(|e| e.kind == "run_archived_unverified")
        .and_then(|e| e.outcome.clone())
        .unwrap();
    assert!(outcome.contains("live_pane"), "{outcome}");
}

#[tokio::test]
async fn open_questions_and_approvals_stay_recorded_on_the_archived_run_and_return_on_restore() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "down", "empty");
    let (_, run) = stale_run(&hub, "default");
    let (waiting, saved) = {
        let mut store = hub.store.lock().unwrap();
        let waiting = store.ask_question(&run, "still open?", &[]).unwrap().id;
        let saved = store.ask_question(&run, "answered?", &[]).unwrap().id;
        store.answer_question(&saved, "yes").unwrap();
        store
            .update_run(&run, |r| r.native_approval_pending = true)
            .unwrap();
        (waiting, saved)
    };
    let questions = hub.store.lock().unwrap().data.questions.clone();
    let warnings = listed(&hub, &run).await;
    for code in ["open_question", "saved_answer", "pending_approval"] {
        assert!(codes(&warnings).contains(&code), "{code}: {warnings:?}");
    }
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    archive_confirmed(&hub, &run).await;
    {
        let store = hub.store.lock().unwrap();
        assert_eq!(store.data.questions, questions, "recorded, not resolved");
        assert!(store.question(&waiting).is_some() && store.question(&saved).is_some());
        assert!(store.data.runs[0].native_approval_pending);
    }
    let restored = hub
        .store
        .lock()
        .unwrap()
        .set_run_archived(&run, false, None)
        .unwrap();
    assert!(restored.archived_ms.is_none());
    let store = hub.store.lock().unwrap();
    assert!(store
        .data
        .questions
        .iter()
        .all(|q| q.status.is_open() || q.status == QuestionStatus::Delivered));
    assert_eq!(
        store.data.questions, questions,
        "Restore returns them as they were"
    );
    assert!(store.data.runs[0].native_approval_pending);
}

#[tokio::test]
async fn archive_sends_no_input_closes_no_pane_and_leaves_the_map_file_untouched() {
    let rig = PromptRig::new("idle");
    let map = rig.dir.path().join("map.md");
    let issue = "# Map\nType: map\nStatus: claimed\n";
    std::fs::write(&map, issue).unwrap();
    let before = std::fs::read(&map).unwrap();
    let held = failed_map_run(&rig.hub, "local");
    rig.hub
        .store
        .lock()
        .unwrap()
        .update_run(&held, |r| {
            if let Some(preview) = r.source_preview.as_mut() {
                if let crate::planning::RunSource::Map { source, .. } = &mut preview.source {
                    source.checkout = rig.dir.path().to_str().unwrap().into();
                    source.path = "map.md".into();
                }
            }
        })
        .unwrap();
    // A live pane, an open question and a map claim: each is listed.
    let live = listed(&rig.hub, &rig.run).await;
    assert!(codes(&live).contains(&"live_pane"), "{live:?}");
    let claim = listed(&rig.hub, &held).await;
    assert!(codes(&claim).contains(&"map_claim"), "{claim:?}");
    archive_confirmed(&rig.hub, &rig.run).await;
    let run = archive_confirmed(&rig.hub, &held).await;
    assert!(run.archived_ms.is_some());
    assert!(!run.claim_abandoned, "the claim is kept, not abandoned");
    assert!(
        run.holds_ticket_claim(),
        "the claim stays listed on the run"
    );
    assert!(rig.sends().is_empty(), "no input sent: {:?}", rig.sends());
    assert_eq!(rig.closes(), 0, "no pane closed");
    let calls = std::fs::read_to_string(rig.dir.path().join("calls")).unwrap_or_default();
    assert!(calls.trim().is_empty(), "the fake Herdr saw: {calls}");
    assert_eq!(
        std::fs::read(&map).unwrap(),
        before,
        "map file byte-identical"
    );
}

#[tokio::test]
async fn deleting_an_unverified_archived_scope_needs_its_own_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, _) = stale_hub(dir.path(), "default", "down", "empty");
    let (project, run) = stale_run(&hub, "drover-demo");
    let scope = crate::lifecycle::Scope::Project(project.clone());
    scope_confirm(&hub, &scope).await;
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
    assert!(!listed(&hub, &run).await.is_empty());
    assert!(hub.dismiss_question(&question).await.is_err());
    let controls = hub.run_controls(&run).await;
    assert!(controls.map_or(true, |c| !c.exit.enabled && !c.interrupt.enabled));
    assert!(hub.recorded_run(&run).unwrap().archived_ms.is_none());
    // Nothing but read-only snapshots ran: no agent, pane, tab or workspace call.
    assert_only_snapshots(&log);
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
                input_box_unverified: false,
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
    assert!(closure.archive_blocked.unwrap().contains("question"));
}

#[tokio::test]
async fn a_verified_exit_leaves_a_run_with_a_ticket_claim_exited_and_un_archived() {
    let rig = PromptRig::new("idle");
    let held = failed_map_run(&rig.hub, "local");
    {
        let mut store = rig.hub.store.lock().unwrap();
        let (token, preview, stage) = {
            let r = store.data.runs.iter().find(|r| r.id == held).unwrap();
            (
                r.source_request_id.clone(),
                r.source_preview.clone(),
                r.source_stage,
            )
        };
        store
            .update_run(&rig.run, |r| {
                r.source_request_id = token;
                r.source_preview = preview;
                r.source_stage = stage;
            })
            .unwrap();
    }
    rig.confirm_exit();
    rig.hub.finish_exits().await;
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    assert_eq!(rig.closes(), 1, "the pane still closes");
    assert!(
        run.archived_ms.is_none(),
        "a held claim is the owner's to confirm"
    );
    let reason = run.exit_closure.unwrap().archive_blocked.unwrap();
    assert!(reason.contains("ticket claim"), "{reason}");
}

#[tokio::test]
async fn an_archived_unverified_run_stays_archived_and_loses_its_unverified_mark() {
    let rig = PromptRig::new("idle");
    rig.hub
        .store
        .lock()
        .unwrap()
        .set_run_archived(
            &rig.run,
            true,
            Some(crate::state::ArchiveOverrides {
                codes: vec!["target_changed".into()],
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
async fn a_never_started_run_with_an_unreleased_claim_lists_it_and_archive_keeps_the_claim() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let id = failed_map_run(&hub, "offline-host");
    let warnings = listed(&hub, &id).await;
    assert_eq!(codes(&warnings), ["map_claim"], "{warnings:?}");
    assert!(hub.recorded_run(&id).unwrap().archived_ms.is_none());
    let run = archive_confirmed(&hub, &id).await;
    assert!(run.archived_ms.is_some());
    assert!(
        run.holds_ticket_claim(),
        "the claim stays on the archived run"
    );
    assert!(!run.claim_abandoned);
}

#[tokio::test]
async fn only_a_gone_or_rebound_spoke_or_a_changed_connected_target_is_evidence_for_a_remote_run() {
    use crate::host::HostState::{Connected, Connecting};
    let dir = tempfile::tempdir().unwrap();
    let (hub, log) = stale_hub(dir.path(), "default", "live", "live");
    let run = remote_stale_run(&hub);
    // A momentary disconnect, a connected spoke with no target and a connected
    // spoke on the same target prove nothing: no stale evidence is recorded.
    for (state, target) in [
        (Connecting, Some("drover-demo")),
        (Connected, None),
        (Connected, Some("drover-demo")),
    ] {
        remote_link(&hub, "mac-mini", state, target);
        let warnings = listed(&hub, &run).await;
        assert!(
            !codes(&warnings)
                .iter()
                .any(|c| ["target_changed", "spoke_unreachable"].contains(c)),
            "{warnings:?}"
        );
    }
    // A connected spoke now on another target is a changed target.
    remote_link(&hub, "mac-mini", Connected, Some("other-session"));
    let warnings = listed(&hub, &run).await;
    assert!(codes(&warnings).contains(&"target_changed"), "{warnings:?}");
    assert!(archive_confirmed(&hub, &run).await.archived_ms.is_some());
    assert!(calls(&log).is_empty(), "no remote or local call");
}

#[tokio::test]
async fn a_bulk_preview_changes_nothing_even_for_a_run_without_warnings() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let id = failed_map_run(&hub, "offline-host");

    let previews = hub
        .preview_archive_runs(&[id.clone(), "run_missing".into()])
        .await
        .unwrap();

    assert_eq!(previews[0].warnings, listed(&hub, &id).await);
    assert!(previews[1].problem.is_some());
    let clean = {
        let mut s = hub.store.lock().unwrap();
        let w = s.data.workstreams[0].id.clone();
        let r = s.create_run(&w, "claude", "/tmp", "demo").unwrap();
        s.update_run(&r.id, |r| {
            r.status = RunStatus::Failed;
            r.no_herdr_launch_attempt = true;
        })
        .unwrap();
        r.id
    };
    let previews = hub
        .preview_archive_runs(std::slice::from_ref(&clean))
        .await
        .unwrap();
    assert!(previews[0].warnings.is_empty(), "{:?}", previews[0]);
    assert!(hub.recorded_run(&clean).unwrap().archived_ms.is_none());
}

#[tokio::test]
async fn a_bulk_archive_skips_runs_whose_warnings_differ_from_the_confirmed_ones() {
    use crate::lifecycle::{BulkOutcome, ConfirmedArchive};
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let unchanged = failed_map_run(&hub, "offline-host");
    let gained = failed_map_run(&hub, "offline-host");
    let lost = failed_map_run(&hub, "offline-host");
    let mut confirmed = Vec::new();
    for preview in hub
        .preview_archive_runs(&[unchanged.clone(), gained.clone(), lost.clone()])
        .await
        .unwrap()
    {
        confirmed.push(ConfirmedArchive {
            run_id: preview.run_id,
            acknowledged: keys(&preview.warnings),
        });
    }
    // One run gains a warning; another loses the one that was confirmed.
    confirmed[1].acknowledged.clear();
    confirmed[2]
        .acknowledged
        .push(format!("{lost}/open_question:1#00000000"));

    let results = hub.archive_runs(&confirmed).await.unwrap();

    assert!(matches!(results[0].outcome, BulkOutcome::Archived));
    for (result, id) in [(&results[1], &gained), (&results[2], &lost)] {
        assert!(
            matches!(&result.outcome, BulkOutcome::Changed { warnings } if !warnings.is_empty()),
            "{result:?}"
        );
        assert!(hub.recorded_run(id).unwrap().archived_ms.is_none());
    }
    assert!(hub.recorded_run(&unchanged).unwrap().archived_ms.is_some());
    let again = hub.archive_runs(&confirmed[..1]).await.unwrap();
    assert!(matches!(&again[0].outcome, BulkOutcome::Failed { .. }));
}
