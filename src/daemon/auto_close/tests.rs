use crate::daemon::test_support::hub;
use crate::daemon::*;

#[test]
fn auto_close_minimum_grace_uses_monotonic_time_and_new_grace_resets_it() {
    let dir = tempfile::tempdir().unwrap();
    let h = hub(dir.path());
    let mut run = {
        let mut store = h.store.lock().unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        store.create_run(&w.id, "codex", "/tmp", "none").unwrap()
    };
    run.auto_close.phase = crate::auto_close::Phase::Grace;
    run.auto_close.started_ms = Some(1);
    run.auto_close.deadline_ms = Some(2);
    assert!(
        !h.auto_close_grace_due(&run),
        "Expired wall-clock timestamp cannot cause early input"
    );
    h.auto_close_graces
        .lock()
        .unwrap()
        .get_mut(&run.id)
        .unwrap()
        .1 = tokio::time::Instant::now() - Duration::from_millis(crate::auto_close::GRACE_MS + 1);
    assert!(h.auto_close_grace_due(&run));
    run.auto_close.started_ms = Some(3);
    assert!(
        !h.auto_close_grace_due(&run),
        "Replacement grace must receive a full new monotonic interval"
    );
}
#[tokio::test]
async fn auto_close_reads_answer_hash_from_original_authority_and_refuses_retargeting() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("issues")).unwrap();
    std::fs::write(dir.path().join("map.md"), "# Synthetic auto-close map\n").unwrap();
    let ticket_path = dir.path().join("issues/01-fixture.md");
    let original = "# Synthetic ticket\nType: build\nStatus: open\n";
    std::fs::write(&ticket_path, original).unwrap();
    let h = hub(dir.path());
    let (project, workstream) = {
        let mut store = h.store.lock().unwrap();
        let p = store.create_project("Synthetic auto-close").unwrap();
        let w = store.create_workstream(&p.id, "Fixture").unwrap();
        store.data.projects[0]
            .checkouts
            .insert(LOCAL_HOST.into(), dir.path().to_string_lossy().into());
        store.save().unwrap();
        (p.id, w.id)
    };
    let map = h
        .register_map(None, &project, LOCAL_HOST, "map.md", Some(&workstream))
        .await
        .unwrap();
    let run = {
        let mut store = h.store.lock().unwrap();
        let preview = crate::planning::preview(
            &store.data,
            &crate::planning::SourceRequest::Map {
                map_id: map.id.clone(),
                ticket: 1,
            },
            &Default::default(),
            "none",
        )
        .unwrap();
        store
            .create_source_run("auto-close-fixture", &preview, "none")
            .unwrap()
            .0
    };
    let open = h.auto_close_ticket(&run).await.unwrap().unwrap();
    assert_eq!(open.status, "open");
    assert!(!open.has_answer);
    std::fs::write(
        &ticket_path,
        original.replace("Status: open", "Status: resolved")
            + "\n## Answer\nSynthetic result verified.\n",
    )
    .unwrap();
    let resolved = h.auto_close_ticket(&run).await.unwrap().unwrap();
    assert_eq!(resolved.status, "resolved");
    assert!(resolved.has_answer);
    assert_ne!(open.content_hash, resolved.content_hash);
    assert!(resolved.content_hash.starts_with("sha256:"));
    assert!(Hub::auto_close_evidence_current(
        &h.store.lock().unwrap().data,
        &resolved
    ));
    std::fs::write(&ticket_path, "# Synthetic ticket\nType: build\nStatus: resolved\nReview before close: yes\n\n## Answer\nChanged result.\n").unwrap();
    let changed = h.auto_close_ticket(&run).await.unwrap().unwrap();
    assert!(changed.review_before_close);
    assert_ne!(resolved.content_hash, changed.content_hash);
    assert!(
        !Hub::auto_close_evidence_current(&h.store.lock().unwrap().data, &resolved),
        "Old accepted bytes cannot authorize current close"
    );
    std::fs::remove_file(&ticket_path).unwrap();
    assert!(
        h.auto_close_ticket(&run).await.is_err(),
        "Missing source ticket cannot establish eligibility"
    );
    std::fs::write(&ticket_path, "# Synthetic ticket\nType: build\nStatus: resolved\n\n## Answer\nRestored verified result.\n").unwrap();
    assert!(h.auto_close_ticket(&run).await.is_ok());
    std::fs::write(dir.path().join("other-map.md"), "# Retargeted source\n").unwrap();
    std::fs::rename(
        dir.path().join("map.md"),
        dir.path().join("original-map.md"),
    )
    .unwrap();
    symlink("other-map.md", dir.path().join("map.md")).unwrap();
    assert!(
        h.auto_close_ticket(&run).await.is_err(),
        "An alias retarget cannot substitute a different authoritative map"
    );
    assert!(
        h.store.lock().unwrap().data.runs[0]
            .control_actions
            .is_empty(),
        "Evidence reads send no native input"
    );
}
