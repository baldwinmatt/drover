use crate::common::*;
use crate::remote::{
    host_view, launched_snapshot, remote, remote_launch, spoke_rpc, wait_host, Remote, FAKE_SSH,
};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

// ---- Herdr workspaces owned per project and workstream (synthetic fixture) ----

fn fake_workspaces_path(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("fake-herdr-workspaces.json")
}

fn fake_workspaces(dir: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(fake_workspaces_path(dir))
        .map(|text| serde_json::from_str(&text).unwrap())
        .unwrap_or_default()
}

fn set_fake_workspaces(dir: &std::path::Path, workspaces: &[serde_json::Value]) {
    std::fs::write(
        fake_workspaces_path(dir),
        serde_json::to_vec(workspaces).unwrap(),
    )
    .unwrap();
}

fn marker_of(label: &str) -> String {
    let start = label.find("[drover:").expect("label has a marker");
    label[start..].to_string()
}

fn state_json(dir: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(state_file(dir)).unwrap()).unwrap()
}

#[test]
fn a_workstream_gets_one_owned_workspace_that_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let env = [("FAKE_HERDR_LOG", log.to_str().unwrap())];
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(first["run"]["status"], "running", "{first}");
    let (_, second) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(second["run"]["status"], "running", "{second}");
    assert_eq!(count(&log, "workspace create --cwd"), 1);
    assert_eq!(count(&log, "tab create --workspace w2 "), 2);
    let workspaces = fake_workspaces(dir.path());
    assert_eq!(workspaces.len(), 1, "{workspaces:?}");
    let label = workspaces[0]["label"].as_str().unwrap();
    assert!(label.starts_with("Alpha / Feature [drover:"), "{label}");
    let token = state_json(dir.path())["herdr_workspaces"][0]["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(label.ends_with(&format!("[drover:{token}]")), "{label}");
    assert!(state_json(dir.path())
        .get("herdr_workspace_intents")
        .is_none());
    stop(h);

    // The binding is persisted: a restarted hub reuses it without creating.
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let (_, third) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(third["run"]["status"], "running", "{third}");
    assert_eq!(count(&log, "workspace create --cwd"), 1);
    assert_eq!(count(&log, "tab create --workspace w2 "), 3);
}

#[test]
fn same_named_workstreams_in_different_projects_get_distinct_workspaces() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let one = named_workstream(&h, &cookie, "Alpha", "Shared name");
    let two = named_workstream(&h, &cookie, "Beta", "Shared name");
    let cwd = dir.path().to_str().unwrap();
    for ws in [&one, &two] {
        let (_, run) = launch(&h, &cookie, ws, cwd);
        assert_eq!(run["run"]["status"], "running", "{run}");
    }
    let state = state_json(dir.path());
    let bindings = state["herdr_workspaces"].as_array().unwrap();
    assert_eq!(bindings.len(), 2);
    assert_ne!(bindings[0]["workspace_id"], bindings[1]["workspace_id"]);
    assert_ne!(bindings[0]["token"], bindings[1]["token"]);
    assert_ne!(bindings[0]["project_id"], bindings[1]["project_id"]);
}

#[test]
fn concurrent_launches_reuse_one_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_WS_CREATE_DELAY", "0.5"),
        ],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let runs: Vec<_> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..3)
            .map(|_| {
                let worker = scope.spawn(|| launch(&h, &cookie, &ws, cwd));
                // Stagger inside the slow create so the launches overlap.
                std::thread::sleep(Duration::from_millis(100));
                worker
            })
            .collect();
        workers.into_iter().map(|w| w.join().unwrap()).collect()
    });
    for (_, run) in &runs {
        assert_eq!(run["run"]["status"], "running", "{run}");
    }
    assert_eq!(count(&log, "workspace create --cwd"), 1);
    assert_eq!(count(&log, "tab create --workspace w2 "), 3);
    assert_eq!(fake_workspaces(dir.path()).len(), 1);
}

#[test]
fn a_present_workspace_with_a_different_marker_is_refused_not_adopted() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(first["run"]["status"], "running", "{first}");
    let pinned_pane = first["run"]["pane_id"].clone();
    // The owner relabels it, or Herdr reuses its ID for something unrelated.
    let mut workspaces = fake_workspaces(dir.path());
    workspaces[0]["label"] = "Somebody else's workspace".into();
    workspaces.push(serde_json::json!({"workspace_id": "w9", "label": "Other [drover:other]"}));
    set_fake_workspaces(dir.path(), &workspaces);
    let (_, refused) = launch(&h, &cookie, &ws, cwd);
    let run = &refused["run"];
    assert_eq!(run["status"], "failed", "{run}");
    let detail = run_view(&h, &cookie, run["id"].as_str().unwrap())["detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        detail.contains("no longer carries Drover's marker"),
        "{detail}"
    );
    assert!(detail.contains("will not adopt"), "{detail}");
    assert_eq!(count(&log, "workspace create --cwd"), 1, "never recreated");
    assert_eq!(count(&log, "tab create"), 1, "no tab in any workspace");
    assert_eq!(fake_workspaces(dir.path()).len(), 2, "nothing was created");
    let after = run_view(&h, &cookie, first["run"]["id"].as_str().unwrap());
    assert_eq!(
        after["pane_id"], pinned_pane,
        "the existing run stays pinned"
    );
}

#[test]
fn a_deleted_workspace_is_recreated_rebound_and_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(first["run"]["status"], "running", "{first}");
    let before = state_json(dir.path())["herdr_workspaces"][0].clone();
    // The owner closed the workspace in Herdr.
    set_fake_workspaces(dir.path(), &[]);
    let (_, second) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(second["run"]["status"], "running", "{second}");
    assert_eq!(count(&log, "workspace create --cwd"), 2);
    let after = state_json(dir.path())["herdr_workspaces"][0].clone();
    assert_ne!(after["token"], before["token"], "a new marker is minted");
    assert_eq!(
        fake_workspaces(dir.path())[0]["workspace_id"],
        after["workspace_id"]
    );
    wait_until("workspace_recreated ledger entry", || {
        std::fs::read_to_string(ledger_file(dir.path()))
            .unwrap_or_default()
            .contains("workspace_recreated")
    });
    let after_first = run_view(&h, &cookie, first["run"]["id"].as_str().unwrap());
    assert_eq!(after_first["pane_id"], first["run"]["pane_id"]);
    assert_eq!(count(&log, "tab close"), 0, "Drover never closes anything");
}

#[test]
fn a_lost_create_reply_is_matched_by_marker_and_never_retried() {
    for mode in ["lost", "signal"] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let h = start_with(
            dir.path(),
            "demo",
            &[
                ("FAKE_HERDR_LOG", log.to_str().unwrap()),
                ("FAKE_HERDR_WS_CREATE", mode),
            ],
        );
        let cookie = login(&h);
        let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
        let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
        assert_eq!(run["run"]["status"], "running", "{mode}: {run}");
        assert_eq!(count(&log, "workspace create --cwd"), 1, "{mode}");
        assert_eq!(fake_workspaces(dir.path()).len(), 1, "{mode}");
        let state = state_json(dir.path());
        assert_eq!(
            state["herdr_workspaces"][0]["workspace_id"],
            fake_workspaces(dir.path())[0]["workspace_id"]
        );
        assert!(state.get("herdr_workspace_intents").is_none(), "{mode}");
    }
}

#[test]
fn a_journalled_create_is_found_by_its_marker_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let env = [("FAKE_HERDR_LOG", log.to_str().unwrap())];
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    stop(h);
    // The hub died after journalling and after Herdr created the workspace.
    let mut state = state_json(dir.path());
    let project_id = first_project_id(dir.path());
    state["herdr_workspace_intents"] = serde_json::json!([{
        "project_id": project_id,
        "workstream_id": ws,
        "host": "local",
        "target": {"backend": "tui", "session": "demo", "socket": null, "machine": null},
        "request_id": "workspace_test",
        "token": "journalled-token",
        "started_ms": 1,
        "outcome_unknown": true
    }]);
    std::fs::write(state_file(dir.path()), serde_json::to_vec(&state).unwrap()).unwrap();
    set_fake_workspaces(
        dir.path(),
        &[
            serde_json::json!({"workspace_id": "w5", "label": "Alpha / Feature [drover:journalled-token]"}),
        ],
    );
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "running", "{run}");
    assert_eq!(
        count(&log, "workspace create --cwd"),
        0,
        "matched, not retried"
    );
    assert_eq!(count(&log, "tab create --workspace w5 "), 1);
    let state = state_json(dir.path());
    assert_eq!(state["herdr_workspaces"][0]["workspace_id"], "w5");
    assert!(state.get("herdr_workspace_intents").is_none());
}

#[test]
fn an_unmatched_unknown_create_is_not_retried_until_it_settles() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let env = [("FAKE_HERDR_LOG", log.to_str().unwrap())];
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    stop(h);
    let mut state = state_json(dir.path());
    let project_id = first_project_id(dir.path());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    state["herdr_workspace_intents"] = serde_json::json!([{
        "project_id": project_id,
        "workstream_id": ws,
        "host": "local",
        "target": {"backend": "tui", "session": "demo", "socket": null, "machine": null},
        "request_id": "workspace_in_flight",
        "token": "not-in-herdr",
        "started_ms": now,
        "outcome_unknown": true
    }]);
    std::fs::write(state_file(dir.path()), serde_json::to_vec(&state).unwrap()).unwrap();
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "failed", "{run}");
    let detail = run_view(&h, &cookie, run["run"]["id"].as_str().unwrap())["detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(detail.contains("unknown outcome"), "{detail}");
    assert_eq!(count(&log, "workspace create --cwd"), 0);
    assert_eq!(count(&log, "tab create"), 0);
}

#[test]
fn a_refused_workspace_create_fails_the_launch_before_any_tab() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_WS_CREATE", "fail"),
        ],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "failed", "{run}");
    let detail = run_view(&h, &cookie, run["run"]["id"].as_str().unwrap())["detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        detail.contains("could not create the workspace"),
        "{detail}"
    );
    assert_eq!(count(&log, "tab create"), 0);
    assert!(state_json(dir.path())
        .get("herdr_workspace_intents")
        .is_none());
}

#[test]
fn missing_workspace_capability_is_a_named_refusal_without_a_fallback() {
    {
        let (name, env) = ("no workspace command", ("FAKE_HERDR_NO_WORKSPACE_API", "1"));
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let h = start_with(
            dir.path(),
            "demo",
            &[("FAKE_HERDR_LOG", log.to_str().unwrap()), env],
        );
        let cookie = login(&h);
        let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
        let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
        assert_eq!(run["run"]["status"], "failed", "{name}: {run}");
        let detail = run_view(&h, &cookie, run["run"]["id"].as_str().unwrap())["detail"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            detail.contains("Workspace grouping is unavailable")
                && detail.contains("Herdr 0.9.5 or newer"),
            "{name}: {detail}"
        );
        assert_eq!(
            count(&log, "tab create"),
            0,
            "{name}: no fallback workspace"
        );
    }
}

#[test]
fn a_changed_herdr_target_binds_a_separate_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let env = [("FAKE_HERDR_ALLOW_SESSION", "other")];
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(first["run"]["status"], "running", "{first}");
    stop(h);
    let h = start_with(dir.path(), "other", &env);
    let cookie = login(&h);
    let (_, second) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(second["run"]["status"], "running", "{second}");
    let state = state_json(dir.path());
    let bindings = state["herdr_workspaces"].as_array().unwrap();
    assert_eq!(bindings.len(), 2, "one binding per exact Herdr target");
    assert_eq!(bindings[0]["target"]["session"], "demo");
    assert_eq!(bindings[1]["target"]["session"], "other");
    assert_ne!(bindings[0]["token"], bindings[1]["token"]);
}

#[test]
fn renames_are_not_pushed_and_do_not_change_the_binding() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(first["run"]["status"], "running", "{first}");
    let label_before = fake_workspaces(dir.path())[0]["label"].clone();
    let (status, renamed) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/edit"),
        r#"{"name":"Renamed feature","slug":"renamed-feature"}"#,
    );
    assert_eq!(status, 200, "{renamed}");
    let (_, second) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(second["run"]["status"], "running", "{second}");
    assert_eq!(count(&log, "workspace create --cwd"), 1);
    assert_eq!(count(&log, "workspace rename"), 0);
    assert_eq!(fake_workspaces(dir.path())[0]["label"], label_before);
    assert!(marker_of(label_before.as_str().unwrap()).starts_with("[drover:"));
}

// ---- Renaming a run renames only its own live Herdr tab ----

/// A hub whose fake Herdr hands each new tab its own pane, with a snapshot
/// listing every one, so several runs share one workspace.
fn two_tab_hub(dir: &std::path::Path, extra: &[(&str, &str)]) -> (Hub, std::path::PathBuf) {
    let log = dir.join("calls");
    let counter = dir.join("tab-counter");
    std::fs::write(&counter, "0").unwrap();
    let panes = dir.join("panes.json");
    write_pane_snapshot(
        &panes,
        r#"{"result":{"panes":[
 {"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9","agent_status":"idle","agent":"claude"},
 {"pane_id":"w1:p91","terminal_id":"term_new1","workspace_id":"w1","tab_id":"w1:t91","agent_status":"idle","agent":"claude"}]}}"#,
    )
    .unwrap();
    let mut env = vec![
        ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ("FAKE_HERDR_TAB_COUNTER", counter.to_str().unwrap()),
    ];
    env.extend_from_slice(extra);
    (start_with(dir, "demo", &env), log)
}

fn recorded_tab_label(dir: &std::path::Path, run: &str) -> String {
    let state = state_json(dir);
    let run = state["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run)
        .unwrap()
        .clone();
    run["tab_label"].as_str().unwrap().to_string()
}

/// The tab rename runs after the reply, so tests wait for its effect.
fn wait_recorded_label(dir: &std::path::Path, run: &str, wanted: &str) {
    wait_until("the recorded tab label to follow the rename", || {
        recorded_tab_label(dir, run) == wanted
    });
}

/// Nothing to wait for: give a rename that must NOT happen time to show itself.
fn let_a_rename_not_happen() {
    std::thread::sleep(Duration::from_millis(1500));
}

fn rename_run(h: &Hub, cookie: &str, run: &str, name: &str) -> serde_json::Value {
    let body = serde_json::json!({"agent_kind": "review", "custom_name": name}).to_string();
    let (status, renamed) = post(h, cookie, &format!("/api/runs/{run}/name"), &body);
    assert_eq!(status, 200, "{renamed}");
    renamed
}

#[test]
fn renaming_a_run_renames_only_its_recorded_live_tab() {
    let dir = tempfile::tempdir().unwrap();
    let (h, log) = two_tab_hub(dir.path(), &[]);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    let (_, second) = launch(&h, &cookie, &ws, cwd);
    let (first, second) = (
        first["run"]["id"].as_str().unwrap().to_string(),
        second["run"]["id"].as_str().unwrap().to_string(),
    );
    assert_eq!(count(&log, "tab rename"), 0, "launching renames nothing");
    let before = recorded_tab_label(dir.path(), &second);

    rename_run(&h, &cookie, &second, "Security audit");
    wait_recorded_label(dir.path(), &second, &format!("Security audit [{second}]"));

    let calls = std::fs::read_to_string(&log).unwrap();
    let renames: Vec<_> = calls.lines().filter(|l| l.contains("tab rename")).collect();
    assert_eq!(
        renames,
        [format!("demo tab rename w1:t91 Security audit [{second}]")],
        "only the second run's recorded tab, by its own tab id: {calls}"
    );
    assert_eq!(
        recorded_tab_label(dir.path(), &second),
        format!("Security audit [{second}]")
    );
    assert_ne!(before, recorded_tab_label(dir.path(), &second));
    assert!(!recorded_tab_label(dir.path(), &first).contains("Security"));
}

#[test]
fn a_tab_rename_that_fails_never_fails_the_run_rename_or_moves_the_recorded_label() {
    let dir = tempfile::tempdir().unwrap();
    let (h, log) = two_tab_hub(dir.path(), &[("FAKE_HERDR_TAB_RENAME", "fail")]);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, launched) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run = launched["run"]["id"].as_str().unwrap().to_string();
    let before = recorded_tab_label(dir.path(), &run);

    let renamed = rename_run(&h, &cookie, &run, "Security audit");

    assert_eq!(renamed["run"]["custom_name"], "Security audit", "{renamed}");
    wait_until("the rename to be attempted", || {
        count(&log, "tab rename") == 1
    });
    let_a_rename_not_happen();
    assert_eq!(
        recorded_tab_label(dir.path(), &run),
        before,
        "the recorded label follows only a rename that happened"
    );
    assert_eq!(count(&log, "tab rename"), 1, "the retry has not fallen due");

    // The owner asking again does not wait for that retry.
    rename_run(&h, &cookie, &run, "Security audit");
    wait_until("the rename to be asked again", || {
        count(&log, "tab rename") == 2
    });
}

#[test]
fn a_run_whose_pane_is_no_longer_its_recorded_terminal_renames_no_tab() {
    let dir = tempfile::tempdir().unwrap();
    let (h, log) = two_tab_hub(dir.path(), &[]);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, launched) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run = launched["run"]["id"].as_str().unwrap().to_string();
    // The recorded pane id now belongs to another terminal.
    write_pane_snapshot(
        &dir.path().join("panes.json"),
        r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"someone_else","workspace_id":"w1","tab_id":"w1:t9","agent":"claude"}]}}"#,
    )
    .unwrap();
    rename_run(&h, &cookie, &run, "Security audit");
    let_a_rename_not_happen();
    assert_eq!(count(&log, "tab rename"), 0);
}

#[test]
fn a_rename_that_failed_is_applied_after_the_hub_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let (h, log) = two_tab_hub(dir.path(), &[("FAKE_HERDR_TAB_RENAME", "fail")]);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, launched) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run = launched["run"]["id"].as_str().unwrap().to_string();
    rename_run(&h, &cookie, &run, "Security audit");
    wait_until("the rename to be attempted", || {
        count(&log, "tab rename") == 1
    });
    stop(h);

    let panes = dir.path().join("panes.json");
    let _h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    wait_recorded_label(dir.path(), &run, &format!("Security audit [{run}]"));
}

#[test]
fn a_label_starting_with_a_dash_is_sent_after_the_double_dash() {
    let dir = tempfile::tempdir().unwrap();
    let (h, log) = two_tab_hub(dir.path(), &[]);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, launched) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run = launched["run"]["id"].as_str().unwrap().to_string();
    for name in ["--help", "-x"] {
        rename_run(&h, &cookie, &run, name);
        let wanted = format!("{name} [{run}]");
        wait_recorded_label(dir.path(), &run, &wanted);
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(
            calls
                .lines()
                .any(|l| l == format!("demo tab rename w1:t9 -- {wanted}")),
            "{calls}"
        );
    }
}

#[test]
fn overlapping_renames_of_one_run_end_on_the_latest_name() {
    let dir = tempfile::tempdir().unwrap();
    let hold = dir.path().join("rename-hold");
    let (h, log) = two_tab_hub(
        dir.path(),
        &[("FAKE_HERDR_RENAME_HOLD", hold.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, launched) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run = launched["run"]["id"].as_str().unwrap().to_string();
    // The first rename's Herdr call is held open while the second is requested.
    std::fs::write(&hold, "First").unwrap();
    rename_run(&h, &cookie, &run, "First name");
    wait_until("the first rename to reach Herdr", || {
        count(&log, "tab rename") == 1
    });
    rename_run(&h, &cookie, &run, "Second name");
    // Unserialised, the second rename would finish now and the first, released
    // afterwards, would put the stale name back.
    let_a_rename_not_happen();
    std::fs::remove_file(&hold).unwrap();
    let wanted = format!("Second name [{run}]");
    wait_recorded_label(dir.path(), &run, &wanted);
    let_a_rename_not_happen();
    assert_eq!(recorded_tab_label(dir.path(), &run), wanted);
    let calls = std::fs::read_to_string(&log).unwrap();
    let last = calls
        .lines()
        .rev()
        .find(|l| l.contains("tab rename"))
        .unwrap();
    assert_eq!(
        last,
        format!("demo tab rename w1:t9 {wanted}"),
        "the tab's last rename: {calls}"
    );
}

#[test]
fn a_rename_made_while_launching_reaches_the_tab_once_the_run_is_running() {
    let dir = tempfile::tempdir().unwrap();
    let (h, log) = two_tab_hub(dir.path(), &[("FAKE_HERDR_TAB_DELAY", "3")]);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let body = serde_json::json!({"cwd": dir.path()}).to_string();
    let (status, started) = post(&h, &cookie, &format!("/api/workstreams/{ws}/runs"), &body);
    assert_eq!(status, 200, "{started}");
    assert_eq!(started["run"]["status"], "launching");
    let run = started["run"]["id"].as_str().unwrap().to_string();
    rename_run(&h, &cookie, &run, "Security audit");
    let_a_rename_not_happen();
    assert_eq!(run_view(&h, &cookie, &run)["status"], "launching");
    assert_eq!(count(&log, "tab rename"), 0, "the create has not settled");

    wait_recorded_label(dir.path(), &run, &format!("Security audit [{run}]"));
    assert_eq!(run_view(&h, &cookie, &run)["status"], "running");
    assert_eq!(count(&log, "tab rename"), 1);
}

#[test]
fn a_run_whose_tab_create_is_unconfirmed_is_not_renamed_in_its_tab() {
    let dir = tempfile::tempdir().unwrap();
    let (h, log) = two_tab_hub(dir.path(), &[("FAKE_HERDR_TAB_RESULT", "bad_output")]);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, launched) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(launched["run"]["status"], "unknown", "{launched}");
    let run = launched["run"]["id"].as_str().unwrap().to_string();
    let before = recorded_tab_label(dir.path(), &run);
    rename_run(&h, &cookie, &run, "Security audit");
    let_a_rename_not_happen();
    assert_eq!(count(&log, "tab rename"), 0);
    assert_eq!(recorded_tab_label(dir.path(), &run), before);
}

#[test]
fn a_remote_herdr_that_refuses_the_rename_keeps_the_run_rename_and_the_old_label() {
    let (r, ws) = connected_remote(&[("FAKE_HERDR_TAB_RENAME", "fail")]);
    let cwd = r._dir.path().to_str().unwrap();
    let run = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    let id = run["id"].as_str().unwrap().to_string();
    let hub_dir = r._dir.path().join("hub");
    let before = recorded_tab_label(&hub_dir, &id);
    let renamed = rename_run(&r.hub, &r.cookie, &id, "Security audit");
    assert_eq!(renamed["run"]["custom_name"], "Security audit", "{renamed}");
    wait_until("the refused rename to reach the spoke's Herdr", || {
        count(&r.spoke_log, "tab rename") == 1
    });
    let_a_rename_not_happen();
    assert_eq!(recorded_tab_label(&hub_dir, &id), before);
}

#[test]
fn a_remote_label_starting_with_a_dash_goes_through_the_spoke_after_the_double_dash() {
    let (r, ws) = connected_remote(&[]);
    let cwd = r._dir.path().to_str().unwrap();
    let run = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    let id = run["id"].as_str().unwrap().to_string();
    let hub_dir = r._dir.path().join("hub");
    for name in ["--help", "-x"] {
        rename_run(&r.hub, &r.cookie, &id, name);
        let wanted = format!("{name} [{id}]");
        wait_recorded_label(&hub_dir, &id, &wanted);
        let calls = std::fs::read_to_string(&r.spoke_log).unwrap();
        assert!(
            calls
                .lines()
                .any(|l| l == format!("demo tab rename w1:t9 -- {wanted}")),
            "{calls}"
        );
    }
}

#[test]
fn a_hung_spoke_never_delays_the_run_rename_reply() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let spoke_log = p.join("spoke-herdr.log");
    let panes = p.join("panes.json");
    write_pane_snapshot(&panes, launched_snapshot()).unwrap();
    let spoke = start_spoke(
        &p.join("spoke"),
        &[
            ("FAKE_HERDR_LOG", spoke_log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let shim = write_no_tab_rename_shim_mode(p, "hang");
    let hub = start_args(
        &p.join("hub"),
        "demo",
        FAKE_HERDR,
        &[("FAKE_HERDR_LOG", p.join("hub-herdr.log").to_str().unwrap())],
        &[
            "--host".into(),
            "linux=fakehost".into(),
            "--ssh-bin".into(),
            FAKE_SSH.into(),
            "--remote-drover".into(),
            shim.to_str().unwrap().into(),
            "--spoke-socket".into(),
            spoke.socket.to_str().unwrap().into(),
        ],
    );
    let cookie = login(&hub);
    wait_host(&hub, &cookie, "the spoke to connect", |h| {
        h["state"] == "connected"
    });
    let ws = named_workstream(&hub, &cookie, "Alpha", "Feature");
    let run = remote_launch_settled(&hub, &cookie, &ws, p.to_str().unwrap());
    let id = run["id"].as_str().unwrap().to_string();
    for name in ["Security audit", "Second audit"] {
        let started = Instant::now();
        let renamed = rename_run(&hub, &cookie, &id, name);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the reply to {name:?} waited {:?} for a hung spoke",
            started.elapsed()
        );
        assert_eq!(renamed["run"]["custom_name"], name, "{renamed}");
    }
}

// ---- Herdr workspace create journal, cycle 1 ----

fn seed_workspace_intent(
    dir: &std::path::Path,
    workstream: &str,
    token: &str,
    started_ms: u64,
    outcome_unknown: bool,
) {
    let mut state = state_json(dir);
    let (registry, _) = drover::registry::load(&registry_file(dir))
        .unwrap()
        .unwrap();
    let project_id = serde_json::json!(registry.projects[0].id);
    state["herdr_workspace_intents"] = serde_json::json!([{
        "project_id": project_id,
        "workstream_id": workstream,
        "host": "local",
        "target": {"backend": "tui", "session": "demo", "socket": null, "machine": null},
        "request_id": "workspace_seeded",
        "token": token,
        "started_ms": started_ms,
        "outcome_unknown": outcome_unknown
    }]);
    std::fs::write(state_file(dir), serde_json::to_vec(&state).unwrap()).unwrap();
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn run_detail(h: &Hub, cookie: &str, run: &serde_json::Value) -> String {
    run_view(h, cookie, run["run"]["id"].as_str().unwrap())["detail"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn a_journal_entry_never_marked_unknown_still_blocks_a_second_create() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let env = [("FAKE_HERDR_LOG", log.to_str().unwrap())];
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    stop(h);
    // The hub died after journalling and before it recorded any outcome.
    seed_workspace_intent(dir.path(), &ws, "first-token", now_millis(), false);
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "failed", "{run}");
    assert!(run_detail(&h, &cookie, &run).contains("unknown outcome"));
    assert_eq!(count(&log, "workspace create --cwd"), 0, "no second create");
    let state = state_json(dir.path());
    assert_eq!(
        state["herdr_workspace_intents"][0]["token"], "first-token",
        "the unresolved token is never overwritten"
    );
    // Once Herdr shows its marker the same entry binds, with no create.
    set_fake_workspaces(
        dir.path(),
        &[
            serde_json::json!({"workspace_id": "w4", "label": "Alpha / Feature [drover:first-token]"}),
        ],
    );
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "running", "{run}");
    assert_eq!(count(&log, "workspace create --cwd"), 0);
    assert_eq!(
        state_json(dir.path())["herdr_workspaces"][0]["workspace_id"],
        "w4"
    );
}

#[test]
fn an_old_unmatched_journal_entry_allows_a_fresh_token_after_the_settle_window() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    stop(h);
    seed_workspace_intent(dir.path(), &ws, "stale-token", 1, false);
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "running", "{run}");
    let state = state_json(dir.path());
    assert_ne!(state["herdr_workspaces"][0]["token"], "stale-token");
    assert!(state.get("herdr_workspace_intents").is_none());
}

#[test]
fn an_unrecognised_create_error_is_unknown_and_matched_by_marker() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_WS_CREATE", "error_after"),
        ],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "running", "{run}");
    assert_eq!(count(&log, "workspace create --cwd"), 1);
    assert_eq!(fake_workspaces(dir.path()).len(), 1, "no duplicate");
    assert_eq!(
        state_json(dir.path())["herdr_workspaces"][0]["workspace_id"],
        fake_workspaces(dir.path())[0]["workspace_id"]
    );
}

#[test]
fn an_unrecognised_create_error_with_no_workspace_keeps_the_journal() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_WS_CREATE", "error_nothing"),
        ],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(first["run"]["status"], "failed", "{first}");
    assert!(run_detail(&h, &cookie, &first).contains("unknown outcome"));
    let token = state_json(dir.path())["herdr_workspace_intents"][0]["token"].clone();
    assert!(token.is_string(), "the journal entry is kept");
    let (_, second) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(second["run"]["status"], "failed", "{second}");
    assert_eq!(count(&log, "workspace create --cwd"), 1, "not retried");
    assert_eq!(
        state_json(dir.path())["herdr_workspace_intents"][0]["token"],
        token,
        "the token is never overwritten"
    );
    assert_eq!(count(&log, "tab create"), 0);
}

#[test]
fn a_journal_that_cannot_be_cleared_fails_the_launch_with_a_named_reason() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_WS_CREATE", "fail_blocksave"),
        ],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "failed", "{run}");
    let detail = run_detail(&h, &cookie, &run);
    assert!(
        detail.contains("could not record") && detail.contains("workspace"),
        "{detail}"
    );
    assert_eq!(count(&log, "tab create"), 0);
}

#[test]
fn names_starting_with_a_dash_cannot_break_the_workspace_label() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "-x", "-y");
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "running", "{run}");
    let label = fake_workspaces(dir.path())[0]["label"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(label.starts_with("-x / -y [drover:"), "{label}");
}

#[test]
fn a_snapshot_without_a_workspace_list_is_unreadable_and_creates_no_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_WORKSPACES", ""),
        ],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    // Herdr requires `workspaces` in a snapshot. Without it the session is not
    // readable, so the launch refuses like an unsupported Herdr: no workspace
    // is created and nothing falls back to another one.
    assert_eq!(run["run"]["status"], "failed", "{run}");
    let detail = run_detail(&h, &cookie, &run);
    assert!(
        detail.contains("Workspace grouping is unavailable")
            && detail.contains("does not list workspaces"),
        "{detail}"
    );
    assert_eq!(count(&log, "workspace create --cwd"), 0);
    assert_eq!(count(&log, "tab create"), 0);
    assert!(state_json(dir.path())
        .get("herdr_workspace_intents")
        .is_none());
}

// ---- Remote Herdr workspaces through the spoke (ticket 22; SYNTHETIC: fake ssh and fake Herdr) ----

fn remote_workspaces_path(r: &Remote) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{}.workspaces.json", r.panes.display()))
}

fn remote_workspaces(r: &Remote) -> Vec<serde_json::Value> {
    std::fs::read_to_string(remote_workspaces_path(r))
        .map(|text| serde_json::from_str(&text).unwrap())
        .unwrap_or_default()
}

fn set_remote_workspaces(r: &Remote, workspaces: &[serde_json::Value]) {
    std::fs::write(
        remote_workspaces_path(r),
        serde_json::to_vec(workspaces).unwrap(),
    )
    .unwrap();
}

/// Launch on host `linux` and wait until the run leaves `launching`.
fn remote_launch_settled(h: &Hub, cookie: &str, ws: &str, cwd: &str) -> serde_json::Value {
    let (st, v) = remote_launch(h, cookie, ws, cwd);
    assert_eq!(st, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("the remote run to leave launching", || {
        run_view(h, cookie, &id)["status"] != "launching"
    });
    run_view(h, cookie, &id)
}

fn connected_remote(spoke_env: &[(&str, &str)]) -> (Remote, String) {
    let r = remote(spoke_env);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected" && h["spoke_id"].is_string()
    });
    let ws = named_workstream(&r.hub, &r.cookie, "Alpha", "Feature");
    (r, ws)
}

#[test]
fn remote_runs_share_one_owned_workspace_created_by_the_spoke() {
    let (r, ws) = connected_remote(&[]);
    let cwd = r._dir.path().to_str().unwrap();
    let first = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    assert_eq!(first["status"], "running", "{first}");
    let second = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    assert_eq!(second["status"], "running", "{second}");
    // The spoke's Herdr created the workspace once; the hub's own Herdr saw nothing.
    assert_eq!(count(&r.spoke_log, "workspace create --cwd"), 1);
    assert_eq!(count(&r.spoke_log, "tab create --workspace w2 "), 2);
    assert_eq!(count(&r.spoke_log, "tab create --workspace w1 "), 0);
    let hub_log = r._dir.path().join("hub-herdr.log");
    assert_eq!(count(&hub_log, "workspace create"), 0);
    assert_eq!(count(&hub_log, "tab create"), 0);
    let workspaces = remote_workspaces(&r);
    assert_eq!(workspaces.len(), 1, "{workspaces:?}");
    let binding = state_json(r._dir.path().join("hub").as_path())["herdr_workspaces"][0].clone();
    assert_eq!(binding["host"], "linux", "{binding}");
    assert_eq!(binding["workspace_id"], workspaces[0]["workspace_id"]);
    let label = workspaces[0]["label"].as_str().unwrap();
    assert!(label.starts_with("Alpha / Feature "), "{label}");
    assert!(label.ends_with(&format!("[drover:{}]", binding["token"].as_str().unwrap())));
    assert!(
        !first["detail"]
            .as_str()
            .unwrap()
            .contains("grouping skipped"),
        "{first}"
    );
}

#[test]
fn a_remote_workspace_with_a_different_marker_is_refused_and_never_adopted() {
    let (r, ws) = connected_remote(&[]);
    let cwd = r._dir.path().to_str().unwrap();
    let first = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    assert_eq!(first["status"], "running", "{first}");
    let mut workspaces = remote_workspaces(&r);
    workspaces[0]["label"] = "Somebody else's workspace".into();
    set_remote_workspaces(&r, &workspaces);
    let refused = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    assert_eq!(refused["status"], "failed", "{refused}");
    let detail = refused["detail"].as_str().unwrap();
    assert!(
        detail.contains("no longer carries Drover's marker"),
        "{detail}"
    );
    assert!(detail.contains("will not adopt"), "{detail}");
    assert_eq!(count(&r.spoke_log, "workspace create --cwd"), 1);
    assert_eq!(count(&r.spoke_log, "tab create"), 1, "no tab anywhere");
    assert_eq!(remote_workspaces(&r).len(), 1);
    let pinned = run_view(&r.hub, &r.cookie, first["id"].as_str().unwrap());
    assert_eq!(pinned["pane_id"], first["pane_id"]);
}

#[test]
fn a_deleted_remote_workspace_is_recreated_rebound_and_recorded() {
    let (r, ws) = connected_remote(&[]);
    let cwd = r._dir.path().to_str().unwrap();
    let first = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    assert_eq!(first["status"], "running", "{first}");
    let hub_state = r._dir.path().join("hub");
    let before = state_json(&hub_state)["herdr_workspaces"][0].clone();
    set_remote_workspaces(&r, &[]);
    let second = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    assert_eq!(second["status"], "running", "{second}");
    assert_eq!(count(&r.spoke_log, "workspace create --cwd"), 2);
    let after = state_json(&hub_state)["herdr_workspaces"][0].clone();
    assert_ne!(after["token"], before["token"]);
    assert_eq!(
        after["workspace_id"],
        remote_workspaces(&r)[0]["workspace_id"]
    );
    wait_until("workspace_recreated ledger entry", || {
        std::fs::read_to_string(ledger_file(&hub_state))
            .unwrap_or_default()
            .contains("workspace_recreated")
    });
    assert_eq!(count(&r.spoke_log, "tab close"), 0);
}

#[test]
fn a_lost_remote_create_reply_is_matched_by_marker_and_never_retried() {
    for mode in ["lost", "signal"] {
        let (r, ws) = connected_remote(&[("FAKE_HERDR_WS_CREATE", mode)]);
        let run = remote_launch_settled(&r.hub, &r.cookie, &ws, r._dir.path().to_str().unwrap());
        assert_eq!(run["status"], "running", "{mode}: {run}");
        assert_eq!(count(&r.spoke_log, "workspace create --cwd"), 1, "{mode}");
        assert_eq!(remote_workspaces(&r).len(), 1, "{mode}");
        let state = state_json(&r._dir.path().join("hub"));
        assert_eq!(
            state["herdr_workspaces"][0]["workspace_id"],
            remote_workspaces(&r)[0]["workspace_id"],
            "{mode}"
        );
        assert!(state.get("herdr_workspace_intents").is_none(), "{mode}");
    }
}

#[test]
fn a_spoke_whose_herdr_lacks_workspace_create_is_a_named_refusal_without_fallback() {
    let (r, ws) = connected_remote(&[("FAKE_HERDR_NO_WORKSPACE_API", "1")]);
    let run = remote_launch_settled(&r.hub, &r.cookie, &ws, r._dir.path().to_str().unwrap());
    assert_eq!(run["status"], "failed", "{run}");
    let detail = run["detail"].as_str().unwrap();
    assert!(detail.contains("0.9.5 or newer is required"), "{detail}");
    assert_eq!(count(&r.spoke_log, "tab create"), 0, "no fallback tab");
}

/// A stand-in for `drover` on a host that still runs PROTOCOL 5: it relays
/// to the real relay but reports protocol 5 and answers a workspace operation
/// the way an older spoke does, with `bad_request` and an unknown variant.
fn write_old_spoke_shim(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("old-drover.py");
    std::fs::write(
        &path,
        format!(
            r#"#!/usr/bin/env python3
import json, subprocess, sys
child = subprocess.Popen([{real:?}] + sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
for line in sys.stdin:
    op = json.loads(line).get("op", "")
    if op in ("workspace_probe", "workspaces", "create_workspace"):
        out = {{"ok": False, "error": {{"kind": "bad_request", "message": "bad request: unknown variant `" + op + "`, expected one of `hello`"}}}}
        print(json.dumps(out), flush=True)
        continue
    child.stdin.write(line); child.stdin.flush()
    reply = child.stdout.readline()
    if op == "hello":
        out = json.loads(reply)
        out["data"]["protocol"] = 5
        out["data"]["capabilities"] = ["hello-build"]
        reply = json.dumps(out) + "\n"
    sys.stdout.write(reply); sys.stdout.flush()
"#,
            real = env!("CARGO_BIN_EXE_drover")
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn an_older_spoke_gets_a_named_disabled_reason_and_the_run_still_launches() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let spoke_log = p.join("spoke-herdr.log");
    let panes = p.join("panes.json");
    write_pane_snapshot(&panes, launched_snapshot()).unwrap();
    let spoke = start_spoke(
        &p.join("spoke"),
        &[
            ("FAKE_HERDR_LOG", spoke_log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let shim = write_old_spoke_shim(p);
    let hub = start_args(
        &p.join("hub"),
        "demo",
        FAKE_HERDR,
        &[("FAKE_HERDR_LOG", p.join("hub-herdr.log").to_str().unwrap())],
        &[
            "--host".into(),
            "linux=fakehost".into(),
            "--ssh-bin".into(),
            FAKE_SSH.into(),
            "--remote-drover".into(),
            shim.to_str().unwrap().into(),
            "--spoke-socket".into(),
            spoke.socket.to_str().unwrap().into(),
        ],
    );
    let cookie = login(&hub);
    wait_host(&hub, &cookie, "the older spoke to connect", |h| {
        h["state"] == "connected"
    });
    let ws = named_workstream(&hub, &cookie, "Alpha", "Feature");
    let run = remote_launch_settled(&hub, &cookie, &ws, p.to_str().unwrap());
    assert_eq!(run["status"], "running", "{run}");
    let detail = run["detail"].as_str().unwrap();
    assert!(detail.contains("workspace grouping skipped"), "{detail}");
    assert!(detail.contains("PROTOCOL 6"), "{detail}");
    // Today's placement: the session's first workspace; nothing reached its Herdr.
    assert_eq!(count(&spoke_log, "workspace create"), 0);
    assert_eq!(count(&spoke_log, "tab create --workspace w1 "), 1);
    assert!(state_json(&p.join("hub")).get("herdr_workspaces").is_none());
}

#[test]
fn renaming_a_remote_run_renames_its_tab_through_the_spoke() {
    let (r, ws) = connected_remote(&[]);
    let cwd = r._dir.path().to_str().unwrap();
    let run = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    let id = run["id"].as_str().unwrap().to_string();
    assert_eq!(count(&r.spoke_log, "tab rename"), 0);
    rename_run(&r.hub, &r.cookie, &id, "Security audit");
    wait_recorded_label(
        &r._dir.path().join("hub"),
        &id,
        &format!("Security audit [{id}]"),
    );
    let calls = std::fs::read_to_string(&r.spoke_log).unwrap();
    let renames: Vec<_> = calls.lines().filter(|l| l.contains("tab rename")).collect();
    assert_eq!(
        renames,
        [format!("demo tab rename w1:t9 Security audit [{id}]")],
        "{calls}"
    );
    assert_eq!(
        recorded_tab_label(&r._dir.path().join("hub"), &id),
        format!("Security audit [{id}]")
    );
}

/// A stand-in for a spoke from before tab renames: the current protocol, but it
/// answers `rename_tab` the way an older spoke answers an operation it does not
/// know, and lists no `herdr-tab-rename` capability.
fn write_no_tab_rename_shim(dir: &std::path::Path) -> std::path::PathBuf {
    write_no_tab_rename_shim_mode(dir, "unknown")
}

/// `mode` "unknown" answers `rename_tab` like an older spoke; "hang" never answers it.
fn write_no_tab_rename_shim_mode(dir: &std::path::Path, mode: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("no-rename-drover.py");
    std::fs::write(
        &path,
        format!(
            r#"#!/usr/bin/env python3
import json, subprocess, sys
child = subprocess.Popen([{real:?}] + sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
for line in sys.stdin:
    op = json.loads(line).get("op", "")
    if op == "rename_tab" and {mode:?} == "hang":
        import time
        time.sleep(30)
        continue
    if op == "rename_tab":
        out = {{"ok": False, "error": {{"kind": "bad_request", "message": "bad request: unknown variant `rename_tab`, expected one of `hello`"}}}}
        print(json.dumps(out), flush=True)
        continue
    child.stdin.write(line); child.stdin.flush()
    reply = child.stdout.readline()
    if op == "hello":
        out = json.loads(reply)
        out["data"]["capabilities"] = [c for c in out["data"]["capabilities"] if c != "herdr-tab-rename"]
        reply = json.dumps(out) + "\n"
    sys.stdout.write(reply); sys.stdout.flush()
"#,
            real = env!("CARGO_BIN_EXE_drover"),
            mode = mode
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn a_spoke_without_tab_rename_leaves_the_tab_alone_and_the_rename_stands() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let spoke_log = p.join("spoke-herdr.log");
    let panes = p.join("panes.json");
    write_pane_snapshot(&panes, launched_snapshot()).unwrap();
    let spoke = start_spoke(
        &p.join("spoke"),
        &[
            ("FAKE_HERDR_LOG", spoke_log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let shim = write_no_tab_rename_shim(p);
    let hub = start_args(
        &p.join("hub"),
        "demo",
        FAKE_HERDR,
        &[("FAKE_HERDR_LOG", p.join("hub-herdr.log").to_str().unwrap())],
        &[
            "--host".into(),
            "linux=fakehost".into(),
            "--ssh-bin".into(),
            FAKE_SSH.into(),
            "--remote-drover".into(),
            shim.to_str().unwrap().into(),
            "--spoke-socket".into(),
            spoke.socket.to_str().unwrap().into(),
        ],
    );
    let cookie = login(&hub);
    wait_host(&hub, &cookie, "the spoke to connect", |h| {
        h["state"] == "connected"
    });
    let ws = named_workstream(&hub, &cookie, "Alpha", "Feature");
    let run = remote_launch_settled(&hub, &cookie, &ws, p.to_str().unwrap());
    assert_eq!(run["status"], "running", "{run}");
    let id = run["id"].as_str().unwrap().to_string();
    let before = recorded_tab_label(&p.join("hub"), &id);
    let renamed = rename_run(&hub, &cookie, &id, "Security audit");
    assert_eq!(renamed["run"]["custom_name"], "Security audit", "{renamed}");
    let_a_rename_not_happen();
    assert_eq!(count(&spoke_log, "tab rename"), 0);
    assert_eq!(recorded_tab_label(&p.join("hub"), &id), before);
}

/// What the shim spoke does with `create_workspace`.
#[derive(Clone, Copy)]
enum ShimCreate {
    /// Relay it to the real spoke.
    Relay,
    /// Answer `bad_request` the way the real spoke answers a label or
    /// directory it will not pass to Herdr: before Herdr, nothing created.
    BadRequest,
    /// Answer another error kind, which says nothing about whether it ran.
    OtherError,
    /// Exit without a reply: the link drops and the outcome is unknown.
    DropReply,
}

/// A stand-in for `drover` on the execution host, relaying to the real relay.
/// `protocol` is what its Hello reports. `inline_guidance` makes its
/// `prepare_run` reply carry the 1.3 KB agent guidance inline, as a protocol 5
/// spoke does. `create` decides what it does with `create_workspace`.
/// A `protocol` of 0 leaves the field out of Hello.
fn write_shim_spoke(
    dir: &std::path::Path,
    protocol: u32,
    inline_guidance: bool,
    create: ShimCreate,
) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("shim-drover.py");
    std::fs::write(
        &path,
        format!(
            r#"#!/usr/bin/env python3
import json, subprocess, sys
child = subprocess.Popen([{real:?}] + sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
for line in sys.stdin:
    op = json.loads(line).get("op", "")
    if op == "create_workspace" and {create_mode} == "bad_request":
        out = {{"ok": False, "error": {{"kind": "bad_request", "message": "workspace create needs an absolute directory and a label of at most 512 bytes; nothing was sent to Herdr"}}}}
        print(json.dumps(out), flush=True)
        continue
    if op == "create_workspace" and {create_mode} == "other_error":
        out = {{"ok": False, "error": {{"kind": "unavailable", "message": "the spoke could not reach Herdr"}}}}
        print(json.dumps(out), flush=True)
        continue
    if op == "create_workspace" and {create_mode} == "drop":
        sys.exit(1)
    child.stdin.write(line); child.stdin.flush()
    reply = child.stdout.readline()
    out = json.loads(reply)
    if op == "hello":
        out["data"]["capabilities"].remove("managed-codex-opencode")
        if {protocol} == 0:
            out["data"].pop("protocol", None)
        else:
            out["data"]["protocol"] = {protocol}
    if op == "prepare_run" and {inline_guidance}:
        out["data"] += ["--append-system-prompt", "G" * 1300]
    sys.stdout.write(json.dumps(out) + "\n"); sys.stdout.flush()
"#,
            real = env!("CARGO_BIN_EXE_drover"),
            create_mode = match create {
                ShimCreate::Relay => "\"relay\"",
                ShimCreate::BadRequest => "\"bad_request\"",
                ShimCreate::OtherError => "\"other_error\"",
                ShimCreate::DropReply => "\"drop\"",
            },
            inline_guidance = if inline_guidance { "True" } else { "False" },
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A hub whose host `linux` is reached through `write_shim_spoke`, not yet
/// waited on.
fn shimmed_hub(
    protocol: u32,
    inline_guidance: bool,
    create: ShimCreate,
) -> (tempfile::TempDir, std::path::PathBuf, Hub, String, Spoke) {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let spoke_log = p.join("spoke-herdr.log");
    let panes = p.join("panes.json");
    write_pane_snapshot(&panes, launched_snapshot()).unwrap();
    let spoke = start_spoke(
        &p.join("spoke"),
        &[
            ("FAKE_HERDR_LOG", spoke_log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let shim = write_shim_spoke(p, protocol, inline_guidance, create);
    let hub = start_args(
        &p.join("hub"),
        "demo",
        FAKE_HERDR,
        &[("FAKE_HERDR_LOG", p.join("hub-herdr.log").to_str().unwrap())],
        &[
            "--host".into(),
            "linux=fakehost".into(),
            "--ssh-bin".into(),
            FAKE_SSH.into(),
            "--remote-drover".into(),
            shim.to_str().unwrap().into(),
            "--spoke-socket".into(),
            spoke.socket.to_str().unwrap().into(),
        ],
    );
    let cookie = login(&hub);
    (dir, spoke_log, hub, cookie, spoke)
}

/// A hub whose host `linux` is reached through `write_shim_spoke`.
fn shimmed_remote(
    protocol: u32,
    inline_guidance: bool,
    create: ShimCreate,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    Hub,
    String,
    String,
    Spoke,
) {
    let (dir, spoke_log, hub, cookie, spoke) = shimmed_hub(protocol, inline_guidance, create);
    wait_host(&hub, &cookie, "the shimmed spoke to connect", |h| {
        h["state"] == "connected"
    });
    let ws = named_workstream(&hub, &cookie, "Alpha", "Feature");
    (dir, spoke_log, hub, cookie, ws, spoke)
}

#[test]
fn remote_codex_and_opencode_require_the_capability_even_at_protocol_6() {
    let (dir, spoke_log, hub, cookie, ws, _spoke) = shimmed_remote(6, false, ShimCreate::Relay);
    for cli in ["codex", "opencode"] {
        let (status, body) = post(
            &hub,
            &cookie,
            &format!("/api/workstreams/{ws}/runs"),
            &serde_json::json!({"cwd":dir.path(), "host":"linux", "cli":cli}).to_string(),
        );
        assert_eq!(status, 200, "{body}");
        let id = body["run"]["id"].as_str().unwrap();
        wait_until("launch refused by spoke capability gate", || {
            run_view(&hub, &cookie, id)["status"] == "failed"
        });
        let run = run_view(&hub, &cookie, id);
        let detail = run["detail"].as_str().unwrap();
        assert!(detail.contains("managed-codex-opencode"), "{run}");
        assert!(detail.contains("upgrade Drover on host linux"), "{run}");
    }
    assert_eq!(count(&spoke_log, "workspace create --cwd"), 0);
    assert_eq!(count(&spoke_log, "tab create"), 0);
    assert_eq!(count(&spoke_log, "agent start"), 0);
    let state = std::fs::read_to_string(dir.path().join("spoke/agent-state.json")).unwrap();
    assert!(json(&state)["channels"].as_object().unwrap().is_empty());
    let claude = remote_launch_settled(&hub, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(claude["status"], "running", "{claude}");
}

#[test]
fn a_protocol_5_spokes_inline_guidance_launch_says_the_spoke_must_be_upgraded() {
    let (dir, spoke_log, hub, cookie, ws, _spoke) = shimmed_remote(5, true, ShimCreate::Relay);
    let run = remote_launch_settled(&hub, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["status"], "failed", "{run}");
    let detail = run["detail"].as_str().unwrap();
    assert!(detail.contains("speaks protocol 5"), "{detail}");
    assert!(detail.contains("Upgrade Drover on that host"), "{detail}");
    assert!(detail.contains("tools/upgrade-spoke.py"), "{detail}");
    // It names what the hub saw (the older protocol) and hedges the cause.
    assert!(detail.contains("most likely explains it"), "{detail}");
    assert!(
        detail.contains(
            "shorten the Drover state directory path or the model name if that does not help"
        ),
        "{detail}"
    );
    assert!(!detail.contains("and returns the"), "{detail}");
    assert!(
        !detail.contains("Shorten the Drover state directory"),
        "{detail}"
    );
    assert_eq!(count(&spoke_log, "tab create"), 0, "nothing reached Herdr");
}

#[test]
fn a_current_spokes_overlong_launch_keeps_the_shorten_the_path_message() {
    let (dir, spoke_log, hub, cookie, ws, _spoke) = shimmed_remote(6, true, ShimCreate::Relay);
    let run = remote_launch_settled(&hub, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["status"], "failed", "{run}");
    let detail = run["detail"].as_str().unwrap();
    assert!(
        detail.contains("Shorten the Drover state directory path or the model name"),
        "{detail}"
    );
    assert!(!detail.contains("Upgrade Drover"), "{detail}");
    assert_eq!(count(&spoke_log, "tab create"), 0, "nothing reached Herdr");
}

#[test]
fn a_spoke_bad_request_to_create_workspace_is_a_definite_refusal_with_its_message() {
    let (dir, spoke_log, hub, cookie, ws, _spoke) =
        shimmed_remote(6, false, ShimCreate::BadRequest);
    let run = remote_launch_settled(&hub, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["status"], "failed", "{run}");
    let detail = run["detail"].as_str().unwrap();
    assert!(detail.contains("label of at most 512 bytes"), "{detail}");
    assert!(!detail.contains("unknown outcome"), "{detail}");
    assert_eq!(count(&spoke_log, "tab create"), 0);
    // Nothing was created, so no journal entry holds the next create back.
    assert!(state_json(&dir.path().join("hub"))
        .get("herdr_workspace_intents")
        .is_none());
    let again = remote_launch_settled(&hub, &cookie, &ws, dir.path().to_str().unwrap());
    let detail = again["detail"].as_str().unwrap();
    assert!(!detail.contains("unknown outcome"), "{detail}");
}

/// Any create refusal except the spoke's own pre-Herdr `bad_request` leaves the
/// outcome unknown: the journal entry stays and holds the next create back.
fn assert_create_outcome_is_unknown_and_held(create: ShimCreate) {
    let (dir, spoke_log, hub, cookie, ws, _spoke) = shimmed_remote(6, false, create);
    let cwd = dir.path().to_str().unwrap();
    let run = remote_launch_settled(&hub, &cookie, &ws, cwd);
    assert_eq!(run["status"], "failed", "{run}");
    let detail = run["detail"].as_str().unwrap();
    assert!(detail.contains("unknown outcome"), "{detail}");
    assert_eq!(count(&spoke_log, "tab create"), 0);
    let intents = &state_json(&dir.path().join("hub"))["herdr_workspace_intents"];
    assert_eq!(intents.as_array().map(Vec::len), Some(1), "{intents}");
    let again = remote_launch_settled(&hub, &cookie, &ws, cwd);
    let detail = again["detail"].as_str().unwrap();
    assert!(
        detail.contains("unknown outcome and is not retried"),
        "{detail}"
    );
    assert_eq!(count(&spoke_log, "workspace create --cwd"), 0);
}

#[test]
fn a_spoke_error_other_than_bad_request_to_create_workspace_is_an_unknown_outcome_with_the_hold() {
    assert_create_outcome_is_unknown_and_held(ShimCreate::OtherError);
}

#[test]
fn a_dropped_reply_to_create_workspace_is_an_unknown_outcome_with_the_hold() {
    assert_create_outcome_is_unknown_and_held(ShimCreate::DropReply);
}

#[test]
fn a_hello_without_a_protocol_is_refused_at_the_handshake_and_no_launch_is_attempted() {
    // The handshake gate refuses it, so the launch-line fallback never sees an
    // unknown protocol on a connected host: the host stays unreachable.
    let (dir, spoke_log, hub, cookie, _spoke) = shimmed_hub(0, true, ShimCreate::Relay);
    wait_host(
        &hub,
        &cookie,
        "the protocol-less spoke to be refused",
        |h| h["state"] == "unreachable",
    );
    let detail = host_view(&hub, &cookie, "linux")["detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(detail.contains("speaks protocol unknown"), "{detail}");
    assert_eq!(
        count(&spoke_log, "tab create"),
        0,
        "{}",
        dir.path().display()
    );
}

#[test]
fn the_spoke_offers_workspace_operations_under_protocol_6_and_a_capability() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let spoke = start_spoke(
        &dir.path().join("spoke"),
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let hello = spoke_rpc(&spoke, serde_json::json!({"op":"hello"}));
    assert_eq!(hello["data"]["protocol"], 6, "{hello}");
    assert!(hello["data"]["capabilities"]
        .as_array()
        .unwrap()
        .contains(&"herdr-workspaces".into()));
    let probe = spoke_rpc(&spoke, serde_json::json!({"op":"workspace_probe"}));
    assert_eq!(probe["ok"], true, "{probe}");
    let create = serde_json::json!({"op":"create_workspace","request_id":"w-1","cwd":"/tmp","label":"A / B [drover:t]"});
    let created = spoke_rpc(&spoke, create.clone());
    assert_eq!(created["ok"], true, "{created}");
    // A repeated request ID returns the journalled reply and creates nothing.
    assert_eq!(spoke_rpc(&spoke, create)["data"], created["data"]);
    assert_eq!(count(&log, "workspace create --cwd"), 1);
    let listed = spoke_rpc(&spoke, serde_json::json!({"op":"workspaces"}));
    assert_eq!(listed["data"][0]["label"], "A / B [drover:t]", "{listed}");
    // Bounds: an over-long label is refused before Herdr is called.
    let long = spoke_rpc(
        &spoke,
        serde_json::json!({"op":"create_workspace","request_id":"w-2","cwd":"/tmp","label":"x".repeat(4096)}),
    );
    assert_eq!(long["ok"], false, "{long}");
    assert_eq!(count(&log, "workspace create --cwd"), 1);
}

#[test]
fn fake_herdr_logging_resumes_after_the_lock_holder_dies() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let mut holder = ChildGuard(Command::new("python3").args(["-u", "-c",
        "import fcntl, signal, sys; log=open(sys.argv[1], 'a'); fcntl.flock(log, fcntl.LOCK_EX); print('locked'); signal.pause()"
    ]).arg(&log).stdout(Stdio::piped()).spawn().unwrap());
    let mut output = std::io::BufReader::new(holder.stdout.take().unwrap());
    assert_eq!(
        read_line_with_timeout(&mut output, Duration::from_secs(3)).unwrap(),
        "locked\n"
    );
    let mut fixture = ChildGuard(
        Command::new(FAKE_HERDR)
            .args(["--session", "demo", "api", "snapshot"])
            .env_remove("HERDR_SESSION")
            .env_remove("HERDR_SOCKET_PATH")
            .env("FAKE_HERDR_LOG", &log)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        assert!(
            fixture.try_wait().unwrap().is_none(),
            "fixture bypassed the held log lock"
        );
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 0);
        std::thread::sleep(Duration::from_millis(20));
    }
    holder.kill().unwrap();
    holder.wait().unwrap();
    wait_until("fixture to append after the lock holder was killed", || {
        fixture.try_wait().unwrap().is_some()
    });
    assert!(fixture.try_wait().unwrap().unwrap().success());
    assert_eq!(std::fs::read_to_string(log).unwrap(), "demo api snapshot\n");
}

#[test]
fn concurrent_snapshot_readers_only_see_complete_updates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("panes.json");
    let old = format!(r#"{{"panes":[],"label":"{}"}}"#, "a".repeat(256 * 1024));
    let new = format!(r#"{{"panes":[],"label":"{}"}}"#, "b".repeat(256 * 1024));
    write_pane_snapshot(&path, &old).unwrap();
    let start = std::sync::Barrier::new(2);
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            start.wait();
            for _ in 0..40 {
                write_pane_snapshot(&path, &new).unwrap();
                write_pane_snapshot(&path, &old).unwrap();
            }
            done.store(true, std::sync::atomic::Ordering::Release);
        });
        start.wait();
        loop {
            let bytes = std::fs::read(&path).unwrap();
            assert!(
                bytes == old.as_bytes() || bytes == new.as_bytes(),
                "reader observed a partial snapshot of {} bytes",
                bytes.len()
            );
            if done.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
        }
    });
}

fn stop(mut h: Hub) {
    h.child.kill().unwrap();
    h.child.wait().unwrap();
}
