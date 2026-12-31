use super::Observation;
use crate::daemon::test_support::hub;

fn run_with_continuation(action: &str, request: &str) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
    let project = store.create_project("P").unwrap();
    let ws = store.create_workstream(&project.id, "W").unwrap();
    let mut run = store.create_run(&ws.id, "codex", "/tmp", "demo").unwrap();
    run.continuations.push(
        serde_json::from_value(serde_json::json!({
            "request_id": request,
            "preview": {
                "action": action,
                "run_id": run.id,
                "settings": {
                    "workflow_id": "", "workflow_revision": 0, "workflow_name": "",
                    "host": "local", "cwd": "/tmp", "cli": "codex", "model": null,
                    "instructions": "", "prompt": "", "final_prompt": ""
                },
                "target": {"backend": "tui", "session": "demo", "socket": null, "machine": null},
                "spoke_id": null, "exited_ms": null, "native_session": null, "method": ""
            },
            "result_run_id": run.id,
            "at_ms": 1,
            "previous_pane": null, "previous_terminal": null,
            "previous_completed_ms": null,
            "previous_reported_status": null, "previous_reported_ms": null
        }))
        .unwrap(),
    );
    run
}

#[test]
fn a_rename_updates_the_label_slot_of_the_latest_continuation_alone() {
    // A resume with no recorded resume label still goes to `resume_tab_label`.
    let mut run = run_with_continuation("resume", "req-1");
    assert!(run.resume_tab_label.is_none());
    let (label, resumed) = super::renamed_label_slot(&run);
    assert!(resumed);
    assert_eq!(
        label,
        format!("{} [{}] resume req-1", run.display_name(), run.id)
    );
    // A later launch-again continuation goes back to `tab_label`, with no suffix.
    run = run_with_continuation("launch_again", "req-2");
    run.resume_tab_label = Some("older resume label".into());
    let (label, resumed) = super::renamed_label_slot(&run);
    assert!(!resumed);
    assert!(!label.contains(" resume "), "{label}");
    // No continuation at all.
    run.continuations.clear();
    assert!(!super::renamed_label_slot(&run).1);
}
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

fn a_run_without_a_pane(h: &Hub) -> String {
    let mut store = h.store.lock().unwrap();
    let project = store.create_project("P").unwrap();
    let workstream = store.create_workstream(&project.id, "W").unwrap();
    store
        .create_run(&workstream.id, "claude", "/tmp", "none")
        .unwrap()
        .id
}

fn lock_for(h: &Hub, id: &str) -> Arc<tokio::sync::Mutex<()>> {
    h.tab_renames
        .lock()
        .unwrap()
        .entry(id.into())
        .or_default()
        .clone()
}

#[test]
fn two_overlapping_callers_leave_no_lock_entry_behind() {
    let dir = tempfile::tempdir().unwrap();
    let h = hub(dir.path());
    let id = a_run_without_a_pane(&h);
    // Both callers hold a clone when the first finishes, as overlapping renames do.
    let (first, second) = (lock_for(&h, &id), lock_for(&h, &id));
    h.release_tab_rename_lock(&id, first);
    assert_eq!(
        h.tab_renames.lock().unwrap().len(),
        1,
        "a waiter still holds it"
    );
    h.release_tab_rename_lock(&id, second);
    assert!(h.tab_renames.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_tab_renames_leave_no_lock_entry_behind() {
    let dir = tempfile::tempdir().unwrap();
    let h = hub(dir.path());
    let id = a_run_without_a_pane(&h);
    for _ in 0..200 {
        let lock = lock_for(&h, &id);
        let in_flight = lock.lock().await;
        let renames: Vec<_> = (0..4)
            .map(|_| {
                let (h, id) = (h.clone(), id.clone());
                tokio::spawn(async move { h.rename_live_tab(&id).await })
            })
            .collect();
        tokio::task::yield_now().await;
        drop(in_flight);
        // The renames may all finish first, so the test's clone leaves the way theirs do.
        h.release_tab_rename_lock(&id, lock);
        for rename in renames {
            rename.await.unwrap();
        }
        assert!(h.tab_renames.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_rename_arriving_while_another_is_in_flight_waits_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let h = hub(dir.path());
    let id = a_run_without_a_pane(&h);
    let lock = lock_for(&h, &id);
    let in_flight = lock.lock().await;
    let waiting = {
        let (h, id) = (h.clone(), id.clone());
        tokio::spawn(async move { h.rename_live_tab(&id).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !waiting.is_finished(),
        "it must wait for the rename in flight"
    );
    drop(in_flight);
    drop(lock);
    tokio::time::timeout(std::time::Duration::from_secs(5), waiting)
        .await
        .unwrap()
        .unwrap();
    assert!(h.tab_renames.lock().unwrap().is_empty());
}

/// A hub with one live Claude run in `w1:p1` / `term_a` on conversation `sess-1`.
fn cleared_rig(cli: &str) -> (Arc<Hub>, tempfile::TempDir, Run) {
    let dir = tempfile::tempdir().unwrap();
    let h = crate::daemon::test_support::hub(dir.path());
    let run = {
        let mut store = h.store.lock().unwrap();
        let project = store.create_project("P").unwrap();
        let workstream = store.create_workstream(&project.id, "W").unwrap();
        let run = store
            .create_run(&workstream.id, cli, "/work", "none")
            .unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.agent_kind = crate::state::AgentKind::Review;
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("term_a".into());
                r.agent_session = Some("sess-1".into());
            })
            .unwrap();
        store.data.runs[0].clone()
    };
    (h, dir, run)
}

fn live_pane(agent: &str, terminal: &str, session: &str) -> Vec<Pane> {
    vec![serde_json::from_value(serde_json::json!({
        "pane_id": "w1:p1", "terminal_id": terminal, "agent": agent,
        "agent_session": session, "agent_status": "idle", "focused": false, "cwd": "/work"
    }))
    .unwrap()]
}

fn observe(h: &Hub, panes: Vec<Pane>) {
    h.record_attention_observation(LOCAL_HOST, &Ok(panes));
}

fn runs_of(h: &Hub) -> Vec<Run> {
    h.store.lock().unwrap().data.runs.clone()
}

#[test]
fn a_replaced_runs_tab_is_its_successors_to_name() {
    let (h, _dir, old) = cleared_rig("claude");
    observe(&h, live_pane("claude", "term_a", "sess-2"));
    let store = h.store.lock().unwrap();
    let data = &store.data;
    let owners: Vec<_> = data
        .runs
        .iter()
        .filter(|run| super::owns_tab(data, run))
        .map(|run| run.replaces.as_deref())
        .collect();
    assert_eq!(owners, [Some(old.id.as_str())]);
}

#[tokio::test]
async fn a_cleared_claude_conversation_is_adopted_in_place_and_the_old_run_archived() {
    let (h, dir, old) = cleared_rig("claude");
    {
        let mut store = h.store.lock().unwrap();
        store.ask_question(&old.id, "Open question?", &[]).unwrap();
        store
            .update_run(&old.id, |r| {
                r.native_approval_pending = true;
                r.source_request_id = Some("held-claim".into());
            })
            .unwrap();
    }
    let before = h.store.lock().unwrap().data.clone();
    observe(&h, live_pane("claude", "term_a", "sess-2"));
    let runs = runs_of(&h);
    assert_eq!(runs.len(), 2, "one new run");
    let (old_now, new) = (
        runs.iter().find(|r| r.id == old.id).unwrap(),
        runs.iter().find(|r| r.id != old.id).unwrap(),
    );
    assert!(old_now.archived_ms.is_some(), "the old run is archived");
    assert_eq!(old_now.replaced_by.as_deref(), Some(new.id.as_str()));
    assert_eq!(new.replaces.as_deref(), Some(old.id.as_str()));
    assert_eq!(new.workstream_id, old.workstream_id);
    assert_eq!(new.agent_kind, old.agent_kind);
    assert!(new.adopted && new.status == RunStatus::Running);
    assert_eq!(new.pane_id.as_deref(), Some("w1:p1"));
    assert_eq!(new.terminal_id.as_deref(), Some("term_a"));
    assert_eq!(new.agent_session.as_deref(), Some("sess-2"));
    assert!(new.archived_ms.is_none() && new.source_request_id.is_none());

    // Open question, approval and claim stay on the old run, nothing resolved.
    {
        let store = h.store.lock().unwrap();
        let q = store
            .data
            .questions
            .iter()
            .find(|q| q.run_id == old.id)
            .unwrap();
        assert_eq!(q.status, crate::state::QuestionStatus::Waiting);
        assert!(!store.data.questions.iter().any(|q| q.run_id == new.id));
    }
    assert!(old_now.native_approval_pending);
    assert_eq!(old_now.source_request_id.as_deref(), Some("held-claim"));

    // One ledger event names both runs, the pane and both conversations.
    let after = h.store.lock().unwrap().data.clone();
    let events = crate::ledger::changes(&before, &after);
    let replaced: Vec<_> = events.iter().filter(|e| e.kind == "run_replaced").collect();
    assert_eq!(
        replaced.len(),
        1,
        "{:?}",
        events.iter().map(|e| &e.kind).collect::<Vec<_>>()
    );
    let detail = replaced[0].outcome.clone().unwrap_or_default();
    for want in [
        old.id.as_str(),
        new.id.as_str(),
        "w1:p1",
        "sess-1",
        "sess-2",
    ] {
        assert!(detail.contains(want), "{want} in {detail}");
    }
    assert!(
        !events.iter().any(|e| e.kind == "run_archived"),
        "the replacement is the one event for the old run's archive"
    );
    assert!(
        !events.iter().any(|e| e.kind == "run_adopted"),
        "the successor's creation is part of the one replacement event"
    );

    // Repeated polls change nothing, and so does a restart.
    let saved = std::fs::read(dir.path().join("state.json")).unwrap();
    for _ in 0..3 {
        observe(&h, live_pane("claude", "term_a", "sess-2"));
    }
    assert_eq!(runs_of(&h).len(), 2);
    assert_eq!(std::fs::read(dir.path().join("state.json")).unwrap(), saved);
    let reopened = crate::state::Store::open(dir.path().join("state.json")).unwrap();
    assert_eq!(reopened.data.runs.len(), 2);
}

#[tokio::test]
async fn other_mismatches_and_other_runs_are_left_alone_with_their_reasons() {
    // Codex and OpenCode keep today's refusal.
    for cli in ["codex", "opencode"] {
        let (h, _d, _) = cleared_rig(cli);
        observe(&h, live_pane(cli, "term_a", "sess-2"));
        assert_eq!(runs_of(&h).len(), 1, "{cli}");
        assert!(runs_of(&h)[0].archived_ms.is_none(), "{cli}");
    }
    // A remote run, an exited run and an archived run are untouched.
    for edit in ["remote", "exited", "archived"] {
        let (h, _d, run) = cleared_rig("claude");
        h.store
            .lock()
            .unwrap()
            .update_run(&run.id, |r| match edit {
                "remote" => r.host = "other-host".into(),
                "exited" => r.exited_ms = Some(1),
                _ => r.archived_ms = Some(1),
            })
            .unwrap();
        observe(&h, live_pane("claude", "term_a", "sess-2"));
        assert_eq!(runs_of(&h).len(), 1, "{edit}");
    }
    // The agent left the pane: no replacement either.
    let (h, _d, _) = cleared_rig("claude");
    observe(&h, live_pane("codex", "term_a", "sess-2"));
    assert_eq!(runs_of(&h).len(), 1);
}

#[tokio::test]
async fn a_run_follows_its_conversation_to_the_terminal_herdr_restored_it_under() {
    let (h, _d, old) = cleared_rig("claude");
    observe(&h, live_pane("claude", "term_restored", "sess-1"));
    let runs = runs_of(&h);
    assert_eq!(runs.len(), 1, "the same run, not a replacement");
    assert_eq!(runs[0].id, old.id);
    assert_eq!(runs[0].terminal_id.as_deref(), Some("term_restored"));
    assert_eq!(runs[0].pane_id.as_deref(), Some("w1:p1"));
    assert!(runs[0].archived_ms.is_none());
    let live = live_pane("claude", "term_restored", "sess-1");
    assert!(crate::verify::matching_instance(&runs[0], &live, "none").is_ok());
}

#[tokio::test]
async fn a_restart_that_renumbers_the_terminal_and_changes_the_conversation_replaces_the_run() {
    let (h, _d, old) = cleared_rig("claude");
    observe(&h, live_pane("claude", "term_restored", "sess-new"));
    let runs = runs_of(&h);
    assert_eq!(runs.len(), 2, "the old run and its replacement");
    let old_now = runs.iter().find(|r| r.id == old.id).unwrap();
    let new = runs.iter().find(|r| r.id != old.id).unwrap();
    assert!(old_now.archived_ms.is_some());
    assert_eq!(new.replaces.as_deref(), Some(old.id.as_str()));
    assert_eq!(new.terminal_id.as_deref(), Some("term_restored"));
    assert_eq!(new.agent_session.as_deref(), Some("sess-new"));
    let live = live_pane("claude", "term_restored", "sess-new");
    assert!(crate::verify::matching_instance(new, &live, "none").is_ok());
}

#[tokio::test]
async fn a_terminal_that_still_exists_elsewhere_is_not_a_restart() {
    let (h, _d, old) = cleared_rig("claude");
    let mut panes = live_pane("claude", "term_other", "sess-new");
    panes.extend(
        serde_json::from_value::<Vec<Pane>>(serde_json::json!([{
            "pane_id": "w9:p9", "terminal_id": "term_a", "agent": "claude",
            "agent_session": "sess-1", "agent_status": "idle", "focused": false, "cwd": "/work"
        }]))
        .unwrap(),
    );
    observe(&h, panes);
    assert_eq!(runs_of(&h).len(), 1);
    assert!(h.recorded_run(&old.id).unwrap().archived_ms.is_none());
}

#[tokio::test]
async fn a_new_terminal_running_another_cli_is_not_followed() {
    let (h, _d, old) = cleared_rig("claude");
    observe(&h, live_pane("codex", "term_other", "sess-1"));
    let run = h.recorded_run(&old.id).unwrap();
    assert_eq!(run.terminal_id.as_deref(), Some("term_a"));
    assert_eq!(runs_of(&h).len(), 1);
}

#[tokio::test]
async fn a_manual_adopt_of_a_cleared_pane_replaces_the_old_run_in_its_workstream() {
    let (h, _d, old) = cleared_rig("claude");
    let elsewhere = {
        let mut store = h.store.lock().unwrap();
        let project = store.data.projects[0].id.clone();
        store.create_workstream(&project, "Other").unwrap().id
    };
    let live = live_pane("claude", "term_a", "sess-2");
    let adopted = h
        .adopt_observed_pane(&elsewhere, &live[0], &live, crate::state::AgentKind::Design)
        .unwrap();
    let runs = runs_of(&h);
    assert_eq!(runs.len(), 2, "one new run, not a second beside the old");
    let old_now = runs.iter().find(|r| r.id == old.id).unwrap();
    assert!(old_now.archived_ms.is_some());
    assert_eq!(old_now.replaced_by.as_deref(), Some(adopted.id.as_str()));
    assert_eq!(adopted.replaces.as_deref(), Some(old.id.as_str()));
    assert_eq!(
        adopted.workstream_id, old.workstream_id,
        "it stays with the old run, not the picked workstream"
    );
    assert_eq!(adopted.agent_kind, old.agent_kind);
    assert_eq!(adopted.agent_session.as_deref(), Some("sess-2"));
}

#[tokio::test]
async fn a_manual_adopt_of_a_pane_whose_conversation_is_unchanged_is_still_refused() {
    let (h, _d, old) = cleared_rig("claude");
    let live = live_pane("claude", "term_a", "sess-1");
    let error = h
        .adopt_observed_pane(
            &old.workstream_id,
            &live[0],
            &live,
            crate::state::AgentKind::Design,
        )
        .unwrap_err();
    assert!(error.to_string().contains("already tracked"), "{error:#}");
    assert_eq!(runs_of(&h).len(), 1);
}

#[tokio::test]
async fn a_pane_another_live_run_already_tracks_is_not_adopted_twice() {
    let (h, _d, old) = cleared_rig("claude");
    {
        let mut store = h.store.lock().unwrap();
        let other = store
            .create_run(&old.workstream_id, "claude", "/work", "none")
            .unwrap();
        store
            .update_run(&other.id, |r| {
                r.status = RunStatus::Running;
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("term_a".into());
                r.agent_session = Some("sess-2".into());
            })
            .unwrap();
    }
    observe(&h, live_pane("claude", "term_a", "sess-2"));
    assert_eq!(runs_of(&h).len(), 2, "no third run");
    assert!(runs_of(&h).iter().all(|r| r.archived_ms.is_none()));
}

#[tokio::test]
async fn a_failed_save_keeps_both_runs_unchanged() {
    let (h, dir, old) = cleared_rig("claude");
    let tmp = dir.path().join("state.json.tmp");
    std::fs::create_dir(&tmp).unwrap();
    let before = runs_of(&h);
    h.record_attention_observation(LOCAL_HOST, &Ok(live_pane("claude", "term_a", "sess-2")));
    assert_eq!(
        runs_of(&h),
        before,
        "neither the archive nor the new run was kept"
    );
    assert!(h.recorded_run(&old.id).unwrap().replaced_by.is_none());
    std::fs::remove_dir(&tmp).unwrap();
    // Once saving works the next poll does it, exactly once.
    observe(&h, live_pane("claude", "term_a", "sess-2"));
    assert_eq!(runs_of(&h).len(), 2);
}

#[tokio::test]
async fn a_late_report_to_the_replaced_run_is_recorded_without_restoring_it() {
    let (h, _d, old) = cleared_rig("claude");
    observe(&h, live_pane("claude", "term_a", "sess-2"));
    h.store
        .lock()
        .unwrap()
        .report_status(&old.id, "Late report from the cleared conversation")
        .unwrap();
    let run = h.recorded_run(&old.id).unwrap();
    assert!(run.archived_ms.is_some(), "still archived");
    assert_eq!(
        run.reported_status.as_deref(),
        Some("Late report from the cleared conversation")
    );
    assert_eq!(runs_of(&h).len(), 2, "no second replacement");
}

#[test]
fn an_old_state_file_without_the_replacement_links_loads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.json");
    {
        let mut store = crate::state::Store::open(&path).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        store.create_run(&w.id, "claude", "/work", "none").unwrap();
    }
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for run in value["runs"].as_array_mut().unwrap() {
        run.as_object_mut().unwrap().remove("replaced_by");
        run.as_object_mut().unwrap().remove("replaces");
    }
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    let store = crate::state::Store::open(&path).unwrap();
    assert_eq!(store.data.runs.len(), 1);
    assert!(store.data.runs[0].replaced_by.is_none() && store.data.runs[0].replaces.is_none());
}

#[tokio::test]
async fn a_read_request_never_replaces_only_the_poll_does() {
    let (h, _d, old) = cleared_rig("claude");
    let panes = Ok(live_pane("claude", "term_a", "sess-2"));
    // The controls and continuation reads record observations but never replace.
    h.record_run_observation(&old, &panes).unwrap();
    h.record_view_observation(&old, &panes).unwrap();
    assert_eq!(runs_of(&h).len(), 1, "a GET after a clear leaves one run");
    // The monitor poll then replaces.
    h.record_attention_observation(LOCAL_HOST, &panes);
    assert_eq!(runs_of(&h).len(), 2);
}

#[tokio::test]
async fn a_restored_replaced_run_is_never_replaced_twice() {
    let (h, _d, old) = cleared_rig("claude");
    observe(&h, live_pane("claude", "term_a", "sess-2"));
    let successor = h.recorded_run(&old.id).unwrap().replaced_by.unwrap();
    {
        let mut store = h.store.lock().unwrap();
        store.set_run_archived(&old.id, false, None).unwrap();
        store
            .update_run(&successor, |r| r.exited_ms = Some(crate::state::now_ms()))
            .unwrap();
    }
    let panes = Ok(live_pane("claude", "term_a", "sess-2"));
    let current = h.recorded_run(&old.id).unwrap();
    h.record_observation(&current, &panes, Observation::Poll)
        .expect("polls keep working after the restore");
    observe(&h, live_pane("claude", "term_a", "sess-2"));
    assert_eq!(runs_of(&h).len(), 2, "nothing is replaced twice");
    assert_eq!(
        h.recorded_run(&old.id).unwrap().replaced_by.as_deref(),
        Some(successor.as_str())
    );
}

#[tokio::test]
async fn a_replacement_that_cannot_happen_falls_through_to_the_ordinary_observation() {
    let (h, _d, old) = cleared_rig("claude");
    // An archived workstream refuses the new run, but the run's own
    // observation (here a verified exit) must still be recorded.
    {
        let mut store = h.store.lock().unwrap();
        let w = store
            .data
            .workstreams
            .iter()
            .position(|w| w.id == old.workstream_id)
            .unwrap();
        store.data.workstreams[w].archive = Some(crate::lifecycle::Archive {
            at_ms: 1,
            action_id: "a".into(),
            cascade: None,
        });
    }
    let panes = Ok(live_pane("claude", "term_a", "sess-2"));
    let current = h.recorded_run(&old.id).unwrap();
    let observed = h.record_observation(&current, &panes, Observation::Poll);
    assert!(observed.is_ok(), "{observed:?}");
    assert_eq!(runs_of(&h).len(), 1, "no run was created");
    assert!(h.recorded_run(&old.id).unwrap().archived_ms.is_none());
}

#[tokio::test]
async fn uncertain_input_and_unsettled_controls_do_not_block_and_stay_on_the_old_run() {
    use crate::run_controls::{Action, Attempt, Identity, Outcome};
    let (h, _d, old) = cleared_rig("claude");
    h.store
        .lock()
        .unwrap()
        .update_run(&old.id, |r| {
            r.launch_prompt_outcome = Some(crate::state::InputOutcome::DeliveryUnknown);
            r.control_actions.push(Attempt {
                request_id: "exit-1".into(),
                action: Action::Exit,
                identity: Identity::of(r, "v".into()),
                method: "/exit".into(),
                outcome: Outcome::Uncertain,
                at_ms: 1,
                detail: "Unknown delivery".into(),
                owner_confirmed_running_ms: None,
                observed_absent_ms: None,
            });
        })
        .unwrap();
    assert!(h.recorded_run(&old.id).unwrap().controls_unsettled());
    observe(&h, live_pane("claude", "term_a", "sess-2"));
    let runs = runs_of(&h);
    assert_eq!(runs.len(), 2, "neither blocks the replacement");
    let kept = runs.iter().find(|r| r.id == old.id).unwrap();
    assert!(kept.archived_ms.is_some());
    assert!(
        kept.controls_unsettled(),
        "the unsettled control stays recorded"
    );
    assert!(
        kept.unacknowledged_input_ids().contains("initial_task"),
        "the uncertain input stays recorded"
    );
    let new = runs.iter().find(|r| r.id != old.id).unwrap();
    assert!(!new.controls_unsettled() && new.unacknowledged_input_ids().is_empty());
}

#[tokio::test]
async fn exit_on_the_new_run_is_off_until_its_own_process_proof_exists() {
    use crate::run_controls::{capability_on_platform, Action};
    let (h, _d, old) = cleared_rig("claude");
    observe(&h, live_pane("claude", "term_a", "sess-2"));
    let new_id = h.recorded_run(&old.id).unwrap().replaced_by.unwrap();
    let new = h.recorded_run(&new_id).unwrap();
    assert!(h.control_proof(&new).is_none(), "no proof is inherited");
    let pane = live_pane("claude", "term_a", "sess-2").remove(0);
    for action in [Action::Exit, Action::Interrupt] {
        let capability = capability_on_platform(&new, Some(&pane), None, action, "macos");
        assert!(!capability.enabled, "{action:?}: {}", capability.reason);
    }
}

#[tokio::test]
async fn a_late_artifact_report_to_the_replaced_run_is_accepted_without_restoring_it() {
    let (h, _d, old) = cleared_rig("claude");
    observe(&h, live_pane("claude", "term_a", "sess-2"));
    h.store
        .lock()
        .unwrap()
        .report_artifact(
            &old.id,
            "late-doc",
            crate::artifacts::ArtifactReference::Url {
                url: "https://example.com/late".into(),
            },
            None,
            "Late result",
            false,
        )
        .unwrap();
    let store = h.store.lock().unwrap();
    assert!(
        store
            .data
            .artifact_data
            .artifacts
            .iter()
            .any(|a| a.title == "Late result"),
        "the report was recorded"
    );
    assert!(
        store
            .data
            .runs
            .iter()
            .find(|r| r.id == old.id)
            .unwrap()
            .archived_ms
            .is_some(),
        "the run stays archived"
    );
}

#[tokio::test]
async fn a_replaced_ticket_run_stays_one_while_its_claim_stays_on_the_old_run() {
    let (h, dir, old) = cleared_rig("claude");
    let map = dir.path().join("map.md");
    std::fs::write(&map, "# Map\nType: map\nStatus: claimed\n").unwrap();
    let before = std::fs::read(&map).unwrap();
    let held = crate::daemon::test_support::failed_map_run(&h, "local");
    {
        let mut store = h.store.lock().unwrap();
        let (token, preview, stage) = {
            let r = store.data.runs.iter().find(|r| r.id == held).unwrap();
            (
                r.source_request_id.clone(),
                r.source_preview.clone(),
                r.source_stage,
            )
        };
        store
            .update_run(&old.id, |r| {
                r.source_request_id = token;
                r.source_stage = stage;
                r.source_preview = preview;
                if let Some(p) = r.source_preview.as_mut() {
                    if let crate::planning::RunSource::Map { source, .. } = &mut p.source {
                        source.checkout = dir.path().to_str().unwrap().into();
                        source.path = "map.md".into();
                    }
                }
            })
            .unwrap();
    }
    let before_data = h.store.lock().unwrap().data.clone();
    observe(&h, live_pane("claude", "term_a", "sess-2"));
    observe(&h, live_pane("claude", "term_a", "sess-2"));
    let kept = h.recorded_run(&old.id).unwrap();
    assert!(kept.archived_ms.is_some() && kept.holds_ticket_claim());
    assert!(!kept.claim_abandoned);
    assert_eq!(std::fs::read(&map).unwrap(), before, "map bytes unchanged");
    let new = h
        .recorded_run(kept.replaced_by.as_deref().unwrap())
        .unwrap();
    assert_eq!(new.source_preview, kept.source_preview);
    assert!(new.is_map_ticket_run());
    assert!(new.source_request_id.is_none() && !new.holds_ticket_claim());
    let events = crate::ledger::changes(&before_data, &h.store.lock().unwrap().data);
    assert!(!events.iter().any(|e| e.kind == "map_dispatch"));
    let mut exited = new.clone();
    exited.exited_ms = Some(1);
    assert!(!crate::run_controls::claim_needs_attention(
        &h.store.lock().unwrap().data,
        &exited
    ));
}
