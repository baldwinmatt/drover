use super::*;
use crate::daemon::test_support::{failed_map_run, hub};

#[tokio::test]
async fn a_shared_map_observation_gate_outlives_every_observer_but_the_last() {
    // F2b #32: dropping one of several observers must not retire the gate,
    // or a later observer would get a second gate and overlap with them.
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let first = hub.observation_lock("shared");
    let second = hub.observation_lock("shared");
    let third = hub.observation_lock("shared");
    assert_eq!(hub.source_observations.lock().unwrap().len(), 1);
    drop(second);
    assert_eq!(hub.source_observations.lock().unwrap().len(), 1);
    let fourth = hub.observation_lock("shared");
    assert!(Arc::ptr_eq(
        first.gate.as_ref().unwrap(),
        fourth.gate.as_ref().unwrap()
    ));
    let held = first.lock().await;
    assert!(
        tokio::time::timeout(Duration::from_millis(50), fourth.lock())
            .await
            .is_err(),
        "a later observer overlapped the holder"
    );
    drop(held);
    drop((first, third, fourth));
    assert!(hub.source_observations.lock().unwrap().is_empty());
}

#[tokio::test]
async fn map_observation_entries_expire_after_reused_and_cancelled_registrations() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    std::fs::create_dir(dir.path().join("issues")).unwrap();
    let path = dir.path().join("map.md");
    std::fs::write(&path, "# Map\n").unwrap();
    let path = path.canonicalize().unwrap();
    let checkout = path.parent().unwrap().to_str().unwrap();
    let project = {
        let mut store = hub.store.lock().unwrap();
        let p = store.create_project("P").unwrap();
        store
            .configure_project(
                &p.id,
                Some(LOCAL_HOST.into()),
                [(LOCAL_HOST.into(), checkout.into())].into(),
            )
            .unwrap();
        p.id
    };
    let map = hub
        .register_map(None, &project, LOCAL_HOST, "map.md", None)
        .await
        .unwrap();
    let initial = hub.source_observations.lock().unwrap().len();
    for _ in 0..3 {
        let existing = hub
            .register_map_checked(
                None,
                &project,
                LOCAL_HOST,
                "map.md",
                None,
                Some((checkout, path.to_str().unwrap())),
            )
            .await
            .unwrap();
        assert_eq!(existing.id, map.id);
    }
    let gate = hub.observation_lock("cancelled-map");
    let held = gate.lock().await;
    {
        let mut waiting = Box::pin(hub.register_map(
            Some("cancelled-map".into()),
            &project,
            LOCAL_HOST,
            "map.md",
            None,
        ));
        std::future::poll_fn(|cx| {
            assert!(std::future::Future::poll(waiting.as_mut(), cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
    }
    drop(held);
    drop(gate);
    assert_eq!(hub.source_observations.lock().unwrap().len(), initial);
}

fn retired_map(hub: &Hub, checkout: &Path) -> (String, u64) {
    let mut store = hub.store.lock().unwrap();
    let project = store.create_project("Maps").unwrap();
    let source = crate::planning::MapSource {
        host: "local".into(),
        checkout: checkout.to_str().unwrap().into(),
        path: "map.md".into(),
        spoke_id: None,
        herdr_session: "none".into(),
    };
    store
        .data
        .projects
        .iter_mut()
        .find(|p| p.id == project.id)
        .unwrap()
        .checkouts
        .insert("local".into(), source.checkout.clone());
    let mut retired = std::collections::BTreeSet::new();
    retired.insert(3);
    store.data.planning.maps.push(crate::planning::TrackedMap {
        id: "m".into(),
        project_id: project.id,
        source,
        default_workstream_id: None,
        snapshot: None,
        unavailable: None,
        last_checked_ms: 0,
        attention_since_ms: None,
        source_problem_since_ms: None,
        retired_numbers: retired,
        retired_tickets: Default::default(),
        location_binding: None,
        registration_revision: 1,
        archive: None,
    });
    ("m".into(), 1)
}

async fn registered_map(hub: &Hub, dir: &Path) -> crate::planning::TrackedMap {
    std::fs::create_dir_all(dir.join("issues")).unwrap();
    std::fs::write(dir.join("map.md"), "# Lifecycle map\n").unwrap();
    std::fs::write(
        dir.join("issues/01-first.md"),
        "# First\nType: task\nStatus: open\n\n## Demo\nFixture only.\n",
    )
    .unwrap();
    let project = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Lifecycle").unwrap();
        store
            .data
            .projects
            .iter_mut()
            .find(|p| p.id == project.id)
            .unwrap()
            .checkouts
            .insert(LOCAL_HOST.into(), dir.to_string_lossy().into());
        store.save().unwrap();
        project.id
    };
    hub.register_map(None, &project, LOCAL_HOST, "map.md", None)
        .await
        .unwrap()
}
async fn lifecycle(hub: &Arc<Hub>, map: &str, action: crate::planning::MapAction) -> Response {
    let revision = hub
        .store
        .lock()
        .unwrap()
        .data
        .map_lifecycle_preview(map, action)
        .unwrap()
        .registration_revision;
    hub.handle(Request::ApplyMapLifecycle {
        map_id: map.into(),
        action,
        registration_revision: revision,
    })
    .await
}

/// A failed run on `map` whose ticket claim has not been released.
fn failed_run_on(hub: &Hub, map: &crate::planning::TrackedMap) -> String {
    let id = failed_map_run(hub, "local");
    let mut store = hub.store.lock().unwrap();
    store
        .update_run(&id, |r| {
            r.exited_ms = Some(1);
            if let Some(crate::planning::RunSource::Map {
                map_id,
                source,
                registration,
                ..
            }) = r.source_preview.as_mut().map(|p| &mut p.source)
            {
                *map_id = map.id.clone();
                *source = map.source.clone();
                **registration = map.source.clone();
            }
        })
        .unwrap();
    id
}

#[tokio::test]
async fn archive_never_lets_a_pending_claim_release_write_the_source() {
    use crate::planning::MapAction;
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let map = registered_map(&hub, dir.path()).await;
    let ticket = dir.path().join("issues/01-first.md");
    std::fs::write(
        &ticket,
        "# First\nType: task\nStatus: claimed\nDrover claim: token\n\n## Demo\nFixture only.\n",
    )
    .unwrap();
    let run = failed_run_on(&hub, &map);
    assert!(matches!(
        lifecycle(&hub, &map.id, MapAction::Archive).await,
        Response::Map { ok: true, .. }
    ));
    let before = std::fs::read(&ticket).unwrap();
    let work = hub.source_sweep_work(SourceSweep::ReleaseClaims);
    assert!(!work.values().flatten().any(|id| *id == run), "{work:?}");
    assert!(matches!(
        hub.release_failed_source(&run).await,
        ReleaseOutcome::Retained { .. }
    ));
    assert_eq!(std::fs::read(&ticket).unwrap(), before, "source untouched");
    assert!(hub.recorded_run(&run).unwrap().source_release_pending());
    // After Restore the release resumes.
    lifecycle(&hub, &map.id, MapAction::Restore).await;
    let work = hub.source_sweep_work(SourceSweep::ReleaseClaims);
    assert!(work.values().flatten().any(|id| *id == run), "{work:?}");
}

#[tokio::test]
async fn claim_attention_is_quiet_for_archived_and_detached_maps_and_returns_on_restore() {
    use crate::planning::MapAction;
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let map = registered_map(&hub, dir.path()).await;
    let id = failed_run_on(&hub, &map);
    let attention = |hub: &Hub| {
        let store = hub.store.lock().unwrap();
        let run = store.data.runs.iter().find(|r| r.id == id).unwrap();
        (
            claim_attention(&store.data, run),
            crate::run_controls::claim_needs_attention(&store.data, run),
        )
    };
    assert_eq!(attention(&hub), (true, true));
    lifecycle(&hub, &map.id, MapAction::Archive).await;
    assert_eq!(attention(&hub), (false, true));
    lifecycle(&hub, &map.id, MapAction::Restore).await;
    assert_eq!(attention(&hub), (true, true));
    // Detach releases the claim, so the reminder stays gone.
    hub.store
        .lock()
        .unwrap()
        .update_run(&id, |r| r.status = RunStatus::Failed)
        .unwrap();
    lifecycle(&hub, &map.id, MapAction::Detach).await;
    assert!(!attention(&hub).0);
}

#[tokio::test]
async fn archived_map_refuses_a_duplicate_registration_and_offers_restore() {
    use crate::planning::MapAction;
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let map = registered_map(&hub, dir.path()).await;
    assert!(matches!(
        lifecycle(&hub, &map.id, MapAction::Archive).await,
        Response::Map { ok: true, .. }
    ));
    let error = hub
        .register_map(None, &map.project_id, LOCAL_HOST, "map.md", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("archived") && error.contains("Restore"),
        "{error}"
    );
    assert_eq!(hub.store.lock().unwrap().data.planning.maps.len(), 1);
    // The archived registration cannot be edited or refreshed either.
    assert!(hub.refresh_map(&map.id).await.is_err());
    assert!(hub
        .register_map(
            Some(map.id.clone()),
            &map.project_id,
            LOCAL_HOST,
            "map.md",
            None
        )
        .await
        .is_err());
    match lifecycle(&hub, &map.id, MapAction::Restore).await {
        Response::Map { map: restored, .. } => {
            assert!(restored.archive.is_none());
            assert_eq!(restored.unavailable, None, "restore re-read the source");
            assert_eq!(restored.snapshot.unwrap().tickets.len(), 1);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn restore_of_a_missing_source_still_restores_and_marks_it_unavailable() {
    use crate::planning::MapAction;
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let map = registered_map(&hub, dir.path()).await;
    lifecycle(&hub, &map.id, MapAction::Archive).await;
    std::fs::remove_file(dir.path().join("map.md")).unwrap();
    match lifecycle(&hub, &map.id, MapAction::Restore).await {
        Response::Map { map: restored, .. } => {
            assert!(restored.archive.is_none());
            assert!(restored.unavailable.is_some());
            assert!(restored.snapshot.is_some(), "last valid snapshot kept");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn detach_with_a_missing_source_then_re_register_starts_fresh() {
    use crate::planning::MapAction;
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let map = registered_map(&hub, dir.path()).await;
    {
        let mut store = hub.store.lock().unwrap();
        store.data.planning.maps[0].retired_numbers.insert(7);
        store.data.planning.maps[0]
            .retired_tickets
            .insert(7, ("issues/07.md".into(), "Old".into()));
        store.save().unwrap();
    }
    std::fs::remove_file(dir.path().join("map.md")).unwrap();
    assert!(matches!(
        lifecycle(&hub, &map.id, MapAction::Detach).await,
        Response::Done { ok: true }
    ));
    assert!(hub.store.lock().unwrap().data.planning.maps.is_empty());
    std::fs::write(dir.path().join("map.md"), "# Lifecycle map\n").unwrap();
    // The retired ID can never rebind to a later registration.
    let error = hub
        .register_map(
            Some(map.id.clone()),
            &map.project_id,
            LOCAL_HOST,
            "map.md",
            None,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("detached"), "{error}");
    let fresh = hub
        .register_map(None, &map.project_id, LOCAL_HOST, "map.md", None)
        .await
        .unwrap();
    assert_ne!(fresh.id, map.id);
    assert!(fresh.retired_numbers.is_empty() && fresh.retired_tickets.is_empty());
    assert_eq!(fresh.registration_revision, 1);
    let store = hub.store.lock().unwrap();
    assert_eq!(store.data.planning.detached[&map.id].title, "Lifecycle map");
}

#[test]
fn the_ledger_records_archive_restore_detach_and_released_claims() {
    use crate::planning::{DetachedMap, MapArchive};
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let (id, _) = retired_map(&hub, dir.path());
    let old = hub.store.lock().unwrap().data.clone();
    let mut archived = old.clone();
    archived.planning.maps[0].archive = Some(MapArchive { at_ms: 1 });
    let kinds = |from: &crate::state::StateData, to: &crate::state::StateData| {
        crate::ledger::changes(from, to)
            .into_iter()
            .map(|e| (e.kind, e.outcome))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kinds(&old, &archived),
        [("map_archived".to_string(), Some(id.clone()))]
    );
    assert_eq!(
        kinds(&archived, &old),
        [("map_restored".to_string(), Some(id.clone()))]
    );
    let mut detached = old.clone();
    let project_id = detached.planning.maps.remove(0).project_id;
    detached.planning.detached.insert(
        id.clone(),
        DetachedMap {
            project_id,
            title: "Title".into(),
            at_ms: 1,
        },
    );
    assert_eq!(
        kinds(&old, &detached),
        [("map_detached".to_string(), Some(id))]
    );
}

#[tokio::test]
async fn a_release_that_committed_is_not_reported_as_refused_when_the_refresh_is_busy() {
    // F2b #18: the number is free; a retry would say "not retired".
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let (map, revision) = retired_map(&hub, dir.path());
    hub.local_map_reads.lock().unwrap().insert(map.clone());
    let response = hub
        .handle(Request::ReleaseRetiredTicket {
            map_id: map.clone(),
            ticket: 3,
            registration_revision: revision,
        })
        .await;
    assert!(
        matches!(response, Response::Map { ok: true, .. }),
        "{response:?}"
    );
    assert!(hub.store.lock().unwrap().data.planning.maps[0]
        .retired_numbers
        .is_empty());
}

#[tokio::test]
async fn exhausted_local_map_read_capacity_marks_the_map_unavailable() {
    // F2b #18 (second half): an unreadable map must not keep a stale snapshot.
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let (map, _) = retired_map(&hub, dir.path());
    for n in 0..16 {
        hub.local_map_reads
            .lock()
            .unwrap()
            .insert(format!("other{n}"));
    }
    let tracked = hub.refresh_map(&map).await.unwrap();
    assert!(
        tracked
            .unavailable
            .as_deref()
            .is_some_and(|u| u.contains("capacity")),
        "{tracked:?}"
    );
}

#[tokio::test]
async fn an_unreleasable_claim_is_listed_and_kept_when_the_owner_archives() {
    // F2b #2: a dropped host can never confirm the release; the owner can still
    // archive. Archive keeps the claim: it never releases or abandons it.
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let id = failed_map_run(&hub, "offline-host");
    let archive::ArchiveOutcome::NeedsAcknowledgement(warnings) =
        hub.archive_run(&id, &[]).await.unwrap()
    else {
        panic!("a held claim needs confirmation")
    };
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].code, "map_claim");
    assert!(hub.recorded_run(&id).unwrap().archived_ms.is_none());
    let archive::ArchiveOutcome::Archived(run) = hub
        .archive_run(&id, &[warnings[0].key.clone()])
        .await
        .unwrap()
    else {
        panic!("confirmed")
    };
    assert!(run.archived_ms.is_some());
    assert!(run.holds_ticket_claim());
    assert!(!run.claim_abandoned);
}

#[tokio::test]
async fn the_release_sweep_selects_only_runs_with_a_claim_to_release() {
    // F2b #13: a failed Document run can never be released; stop re-listing it.
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let map_run = failed_map_run(&hub, "local");
    let document_run = {
        let mut store = hub.store.lock().unwrap();
        let ws = store.data.workstreams[0].id.clone();
        let run = store.create_run(&ws, "claude", "/tmp", "none").unwrap();
        let preview = store
            .data
            .runs
            .iter()
            .find(|r| r.id == map_run)
            .unwrap()
            .source_preview
            .clone()
            .map(|mut p| {
                p.source = crate::planning::RunSource::Document {
                    artifact_id: "a".into(),
                    attachment_id: "b".into(),
                    attachment_revision: 1,
                    reference: crate::planning::DocumentReference::Url {
                        url: "https://example.com/d".into(),
                    },
                };
                p
            });
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Failed;
                r.source_stage = Some(crate::planning::SourceStage::Claimed);
                r.source_request_id = Some("doc-token".into());
                r.source_preview = preview;
            })
            .unwrap()
            .id
    };
    let work = hub.source_sweep_work(SourceSweep::ReleaseClaims);
    let selected: Vec<&String> = work.values().flatten().collect();
    assert!(selected.contains(&&map_run), "{work:?}");
    assert!(!selected.contains(&&document_run), "{work:?}");
}

#[tokio::test]
async fn archive_stops_the_release_sweep_and_restore_lets_it_act_again() {
    // Archive never leads to a map edit: an archived run's claim is neither
    // selected by the sweep nor released by a direct call.
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let id = failed_map_run(&hub, "local");
    let selected = |hub: &Hub| {
        hub.source_sweep_work(SourceSweep::ReleaseClaims)
            .values()
            .flatten()
            .any(|r| *r == id)
    };
    assert!(selected(&hub), "release pending before archive");
    let archive::ArchiveOutcome::NeedsAcknowledgement(warnings) =
        hub.archive_run(&id, &[]).await.unwrap()
    else {
        panic!("a held claim needs confirmation")
    };
    let keys: Vec<String> = warnings.iter().map(|w| w.key.clone()).collect();
    hub.archive_run(&id, &keys).await.unwrap();
    assert!(!selected(&hub), "the sweep skips an archived run");
    assert!(matches!(
        hub.release_failed_source(&id).await,
        ReleaseOutcome::NotApplicable
    ));
    let run = hub.recorded_run(&id).unwrap();
    assert!(run.holds_ticket_claim(), "the claim stays held");
    hub.store
        .lock()
        .unwrap()
        .set_run_archived(&id, false, None)
        .unwrap();
    assert!(selected(&hub), "Restore lets the sweep act again");
}

#[tokio::test]
async fn the_sweep_leaves_an_archived_claim_and_its_map_file_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let map = dir.path().join("map.md");
    std::fs::write(&map, "# Map\nStatus: claimed\n").unwrap();
    let before = std::fs::read(&map).unwrap();
    let id = failed_map_run(&hub, "local");
    hub.store
        .lock()
        .unwrap()
        .update_run(&id, |r| {
            if let Some(preview) = r.source_preview.as_mut() {
                if let crate::planning::RunSource::Map { source, .. } = &mut preview.source {
                    source.checkout = dir.path().to_str().unwrap().into();
                    source.path = "map.md".into();
                }
            }
        })
        .unwrap();
    let archive::ArchiveOutcome::NeedsAcknowledgement(warnings) =
        hub.archive_run(&id, &[]).await.unwrap()
    else {
        panic!("a held claim needs confirmation")
    };
    let keys: Vec<String> = warnings.iter().map(|w| w.key.clone()).collect();
    hub.archive_run(&id, &keys).await.unwrap();
    // Run the whole sweep: select, then release whatever was selected.
    for (_, ids) in hub.source_sweep_work(SourceSweep::ReleaseClaims) {
        for id in ids {
            hub.release_failed_source(&id).await;
        }
    }
    assert_eq!(
        std::fs::read(&map).unwrap(),
        before,
        "map file byte-identical"
    );
    assert!(hub.recorded_run(&id).unwrap().holds_ticket_claim());
}

#[tokio::test]
async fn an_archived_launching_source_run_still_recovers_to_failed() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let id = failed_map_run(&hub, "local");
    hub.store
        .lock()
        .unwrap()
        .update_run(&id, |r| r.status = RunStatus::Launching)
        .unwrap();
    hub.store
        .lock()
        .unwrap()
        .set_run_archived(&id, true, None)
        .unwrap();
    hub.recover_unstarted_sources();
    let run = hub.recorded_run(&id).unwrap();
    assert_eq!(run.status, RunStatus::Failed, "the record still settles");
    assert!(run.archived_ms.is_some());
    // The map-releasing sweep still skips it.
    assert!(!hub
        .source_sweep_work(SourceSweep::ReleaseClaims)
        .values()
        .flatten()
        .any(|r| *r == id));
}

#[tokio::test]
async fn a_panicking_host_task_does_not_end_the_sweeper_or_stall_its_host() {
    // F2b #9.
    let mut tasks = tokio::task::JoinSet::new();
    let mut hosts = HashMap::new();
    let mut active: HashSet<String> = ["bad".to_string(), "good".to_string()].into();
    let bad = tasks.spawn(async { panic!("injected host failure") });
    hosts.insert(bad.id(), "bad".to_string());
    let good = tasks.spawn(async { "good".to_string() });
    hosts.insert(good.id(), "good".to_string());
    while let Some(result) = tasks.join_next_with_id().await {
        settle_sweep_task(result, &mut hosts, &mut active);
    }
    assert!(active.is_empty(), "{active:?}");
    assert!(hosts.is_empty());
}
