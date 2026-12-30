use super::{cut_relays, launched_snapshot, remote, remote_launch, start_remote_hub, wait_host};
use crate::common::*;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn fake_herdr_rejects_arguments_outside_the_agent_start_contract() {
    let expected = [
        (4, "bad.name", "invalid_agent_name"),
        (6, "unsupported", "invalid_agent_kind"),
        (8, "w1:p99", "pane_not_found"),
        (10, "2000", "invalid_agent_timeout"),
        (10, "300001", "invalid_agent_timeout"),
        (12, "argument\x7f", "invalid_agent_args"),
    ];
    for (index, changed, diagnostic) in expected {
        let mut args = [
            "--session",
            "demo",
            "agent",
            "start",
            "run_fixture",
            "--kind",
            "claude",
            "--pane",
            "w1:p9",
            "--timeout",
            "60000",
            "--",
            "valid argument",
        ];
        args[index] = changed;
        let mut command = Command::new(FAKE_HERDR);
        command
            .args(args)
            .env_remove("HERDR_SESSION")
            .env_remove("HERDR_SOCKET_PATH");
        let stderr = failed_start_stderr(&mut command, diagnostic);
        assert!(stderr.contains(diagnostic), "{stderr}");
    }
}

#[test]
fn a_launch_task_over_the_prompt_limit_is_refused_with_its_limit_named() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let cwd = dir.path().to_str().unwrap();
    let body =
        |count: usize| serde_json::json!({ "cwd": cwd, "prompt": "x".repeat(count) }).to_string();
    let (status, refused) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &body(16001),
    );
    assert_eq!(status, 400, "{refused}");
    assert_eq!(refused["error"], "task exceeds 16000 characters");
    // The limit itself is not an error of this kind.
    let (_, at_limit) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &body(16000),
    );
    assert_ne!(
        at_limit["error"], "task exceeds 16000 characters",
        "{at_limit}"
    );
}

#[test]
fn launch_records_a_durable_run_and_starts_claude() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    let mut h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let cwd = dir.path().to_str().unwrap();

    let (st, v) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(st, 200);
    let run = &v["run"];
    assert_eq!(run["status"], "running", "{run}");
    assert_eq!(run["cli"], "claude");
    assert_eq!(run["pane_id"], "w1:p9");
    assert_eq!(run["terminal_id"], "term_new");
    let id = run["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("run_"));

    // Herdr was asked to create a tab in the snapshot's workspace, then start
    // claude in that pane — nothing else.
    let calls = std::fs::read_to_string(&log).unwrap();
    // The run's workstream owns a workspace; the tab goes there, not into the
    // snapshot's first workspace.
    assert!(
        calls.contains("demo workspace create --cwd") && calls.contains("[drover:"),
        "{calls}"
    );
    assert!(
        calls.contains("demo tab create --workspace w2 --cwd"),
        "{calls}"
    );
    assert!(
        calls.contains(&format!(
            "agent start {id} --kind claude --pane w1:p9 --timeout 60000 --"
        )),
        "{calls}"
    );

    // The run and its ID survive a restart.
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h2 = start(dir.path(), "demo");
    let cookie2 = login(&h2);
    let host2 = format!("127.0.0.1:{}", h2.port);
    let (_, _, b) = req(
        h2.port,
        "GET",
        "/api/run-summaries/v1",
        &host2,
        Some(&cookie2),
        None,
    );
    let v = json(&b);
    assert_eq!(v["runs"][0]["id"], id.as_str());
    assert_eq!(v["runs"][0]["status"], "running");
    assert_eq!(v["runs"][0]["workstream_id"], ws.as_str());
}

#[test]
fn launch_refuses_bad_input_without_creating_a_run() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    for (w, cwd) in [
        (ws.as_str(), "relative/dir"),
        (ws.as_str(), "/definitely/not/here"),
        ("ws_missing", dir.path().to_str().unwrap()),
    ] {
        assert_eq!(launch(&h, &cookie, w, cwd).0, 400, "{w} {cwd}");
    }
    let host = format!("127.0.0.1:{}", h.port);
    let (_, _, b) = req(
        h.port,
        "GET",
        "/api/run-summaries/v1",
        &host,
        Some(&cookie),
        None,
    );
    assert!(json(&b)["runs"].as_array().unwrap().is_empty());
    // Unauthenticated launch is refused.
    let (st, _, _) = req(
        h.port,
        "POST",
        &format!("/api/workstreams/{ws}/runs"),
        &host,
        None,
        Some("{\"cwd\":\"/\"}"),
    );
    assert_eq!(st, 401);
}

#[test]
fn created_tabs_with_malformed_or_signal_lost_replies_remain_inspectable_without_starting_again() {
    let mut failures = Vec::new();
    for outcome in ["bad_output", "signal"] {
        let dir = tempfile::tempdir().unwrap();
        let panes = dir.path().join("panes.json");
        let log = dir.path().join("calls");
        write_pane_snapshot(&panes, launched_snapshot()).unwrap();
        let h = start_with(
            dir.path(),
            "demo",
            &[
                ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
                ("FAKE_HERDR_LOG", log.to_str().unwrap()),
                ("FAKE_HERDR_TAB_RESULT", outcome),
            ],
        );
        let cookie = login(&h);
        let ws = workstream(&h, &cookie);
        let (_, view) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
        if view["run"]["status"] != "unknown" || view["run"]["pane_id"] != "w1:p9" {
            failures.push(format!("local {outcome}: {}", view["run"]));
        }
        assert_eq!(count(&log, "tab create"), 1);
        assert_eq!(count(&log, "agent start"), 0);
        let r = remote(&[("FAKE_HERDR_TAB_RESULT", outcome)]);
        wait_host(&r.hub, &r.cookie, "connected", |h| {
            h["state"] == "connected"
        });
        let ws = workstream(&r.hub, &r.cookie);
        let (_, view) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
        let id = view["run"]["id"].as_str().unwrap();
        wait_until("remote tab creation settled", || {
            run_view(&r.hub, &r.cookie, id)["status"] != "launching"
        });
        let settled = run_view(&r.hub, &r.cookie, id);
        if settled["status"] == "unknown" {
            wait_until("recorded ambiguous tab outcome reconciled", || {
                run_view(&r.hub, &r.cookie, id)["detail"]
                    .as_str()
                    .unwrap()
                    .contains("tab creation has no confirmed result")
            });
        }
        let view = run_view(&r.hub, &r.cookie, id);
        if view["status"] != "unknown" || view["pane_id"] != "w1:p9" {
            failures.push(format!("remote {outcome}: {view}"));
        }
        assert_eq!(count(&r.spoke_log, "tab create"), 1);
        assert_eq!(count(&r.spoke_log, "agent start"), 0);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The label of every `tab create` the fake Herdr logged, in order.
fn created_tab_labels(log: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once("tab create").map(|(_, rest)| rest))
        .filter_map(|rest| rest.split_once(" --label ").map(|(_, label)| label))
        .filter_map(|label| {
            label
                .split_once(" --no-focus")
                .map(|(label, _)| label.to_string())
        })
        .collect()
}

#[test]
fn local_tabs_carry_the_friendly_run_name_and_two_same_cli_runs_stay_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let mut ids = Vec::new();
    for (cli, kind) in [
        ("claude", "review"),
        ("claude", "design"),
        ("codex", "review"),
        ("opencode", "research"),
    ] {
        let (st, v) = post(
            &h,
            &cookie,
            &format!("/api/workstreams/{ws}/runs"),
            &serde_json::json!({"cwd":dir.path(),"cli":cli,"agent_kind":kind}).to_string(),
        );
        assert_eq!(st, 200, "{v}");
        ids.push(v["run"]["id"].as_str().unwrap().to_string());
        let wanted = ids.len();
        wait_until("the tab to be created", || {
            count(&log, "tab create") == wanted
        });
    }
    let labels = created_tab_labels(&log);
    let names = ["Review 1", "Design 1", "Review 2", "Research 1"];
    assert_eq!(labels.len(), 4, "{labels:?}");
    for ((label, id), name) in labels.iter().zip(&ids).zip(names) {
        assert_eq!(label, &format!("{name} [{id}]"));
    }
    let unique: std::collections::BTreeSet<_> = labels.iter().collect();
    assert_eq!(unique.len(), 4, "every tab label is distinct: {labels:?}");
    // The hub recorded the label it used, for finding an unconfirmed create.
    let state = json(&std::fs::read_to_string(state_file(dir.path())).unwrap());
    let recorded = state["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["id"] == ids[0].as_str())
        .unwrap();
    assert_eq!(recorded["tab_label"], format!("Review 1 [{}]", ids[0]));
}

#[test]
fn a_failed_label_save_refuses_the_launch_before_any_tab_create() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let armed = dir.path().join("armed");
    let log = dir.path().join("calls");
    let hub_dir = dir.path().join("hub");
    let h = start_with(
        &hub_dir,
        "demo",
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_FAIL_TAB_LABEL_SAVE", armed.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    std::fs::write(&armed, "fail the tab label write").unwrap();
    let (st, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":dir.path(),"cli":"claude"}).to_string(),
    );
    assert_eq!(st, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("the refused launch to settle", || {
        run_view(&h, &cookie, &id)["status"] == "failed"
    });
    assert!(!armed.exists(), "the label write must actually fail");
    let run = run_view(&h, &cookie, &id);
    let detail = run["detail"].as_str().unwrap();
    assert!(
        detail.contains("could not be saved") && detail.contains("nothing was sent to Herdr"),
        "{detail}"
    );
    assert_eq!(count(&log, "tab create"), 0);
    assert_eq!(count(&log, "agent start"), 0);
    // The refused run keeps no label that was never durably recorded.
    let state = json(&std::fs::read_to_string(state_file(&hub_dir)).unwrap());
    let recorded = state["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id.as_str())
        .unwrap();
    assert!(recorded.get("tab_label").is_none(), "{recorded}");
}

#[test]
fn a_local_unknown_continuation_is_reconciled_by_its_recorded_label_after_a_rename() {
    let dir = tempfile::tempdir().unwrap();
    let hub_dir = dir.path().join("hub");
    let panes = dir.path().join("panes.json");
    std::fs::create_dir_all(&hub_dir).unwrap();
    let mut store = open_store(&hub_dir);
    let project = store.create_project("P").unwrap();
    let ws = store.create_workstream(&project.id, "W").unwrap();
    let settings = drover::workflow::EffectiveLaunch {
        agent_kind: Default::default(),
        workstream_id: ws.id.clone(),
        workflow_id: String::new(),
        workflow_revision: 0,
        workflow_name: "Direct".into(),
        host: "local".into(),
        cwd: dir.path().to_str().unwrap().into(),
        cli: "claude".into(),
        model: None,
        instructions: String::new(),
        prompt: String::new(),
        final_prompt: String::new(),
    };
    let old = store
        .create_run_with_launch(
            &ws.id,
            "claude",
            dir.path().to_str().unwrap(),
            "demo",
            Some(settings),
        )
        .unwrap();
    let old = store
        .update_run(&old.id, |r| {
            r.status = drover::state::RunStatus::Failed;
            r.no_herdr_launch_attempt = true;
        })
        .unwrap();
    let expected =
        drover::continuation::preview(&store.data, &old, drover::continuation::Action::LaunchAgain)
            .unwrap();
    let (new, _) = store.begin_continuation("req-again", &expected).unwrap();
    let recorded = format!("Original name [{}]", new.id);
    store
        .update_run(&new.id, |r| {
            r.status = drover::state::RunStatus::Unknown;
            r.agent_session = Some("sess-again".into());
            r.pane_id = None;
            r.terminal_id = None;
            // The tab was created under the name the run had then; the owner
            // renamed the run afterwards, and an earlier resume's label is stale.
            r.tab_label = Some(recorded.clone());
            r.custom_name = Some("Renamed after the create".into());
            r.resume_tab_label = Some(format!("Earlier [{}] resume req-old", r.id));
        })
        .unwrap();
    drop(store);
    write_pane_snapshot(
        &panes,
        serde_json::json!({"result":{
            "tabs":[
                {"tab_id":"w1:t8","label":format!("Earlier [{}] resume req-old", new.id)},
                {"tab_id":"w1:t9","label":recorded},
            ],
            "panes":[
                {"pane_id":"w1:p8","terminal_id":"term_old","workspace_id":"w1","tab_id":"w1:t8","agent":"claude","agent_session":{"value":"sess-old"}},
                {"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9","agent":"claude","agent_status":"idle","agent_session":{"value":"sess-again"}},
            ]}})
        .to_string(),
    )
    .unwrap();
    let h = start_with(
        &hub_dir,
        "demo",
        &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
    );
    let cookie = login(&h);
    let status = get(&h, &cookie, "/api/continuation-requests/req-again");
    assert_eq!(status["run"]["status"], "running", "{status}");
    assert_eq!(status["run"]["pane_id"], "w1:p9", "{status}");
    assert_eq!(status["run"]["terminal_id"], "term_new", "{status}");
}

/// Native resume is measured for Claude on macOS only.
#[cfg(target_os = "macos")]
#[test]
fn a_failed_resume_label_save_leaves_the_stopped_run_as_one_that_started() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let hub_dir = dir.path().join("hub");
    let log = dir.path().join("calls");
    let armed = dir.path().join("armed");
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, r#"{"result":{"panes":[]}}"#).unwrap();
    // A stopped Claude run whose native process is gone and whose executable
    // is intact, as the resume preview requires.
    let executable = dir.path().join("claude");
    std::fs::write(&executable, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    let meta = std::fs::metadata(&executable).unwrap();
    let mut dead = Command::new("true").spawn().unwrap();
    let dead_pid = dead.id();
    dead.wait().unwrap();
    let mut process = drover::process_identity::ProcessIdentity::current().unwrap();
    process.pid = dead_pid;
    process.executable = executable.to_str().unwrap().into();
    process.image = drover::process_identity::ImageIdentity {
        device: meta.dev(),
        inode: meta.ino(),
        address: 0,
        modified: [meta.mtime(), meta.mtime_nsec()],
        changed: [meta.ctime(), meta.ctime_nsec()],
        size: meta.len(),
    };
    let session = "123e4567-e89b-12d3-a456-426614174000";
    let id = {
        std::fs::create_dir_all(&hub_dir).unwrap();
        let mut store = open_store(&hub_dir);
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let settings = drover::workflow::EffectiveLaunch {
            agent_kind: Default::default(),
            workstream_id: ws.id.clone(),
            workflow_id: String::new(),
            workflow_revision: 0,
            workflow_name: "Direct".into(),
            host: "local".into(),
            cwd: dir.path().to_str().unwrap().into(),
            cli: "claude".into(),
            model: None,
            instructions: String::new(),
            prompt: String::new(),
            final_prompt: String::new(),
        };
        let run = store
            .create_run_with_launch(
                &ws.id,
                "claude",
                dir.path().to_str().unwrap(),
                "demo",
                Some(settings),
            )
            .unwrap();
        let identity = drover::run_controls::Identity {
            host: run.host.clone(),
            spoke_id: run.spoke_id.clone(),
            target: run.herdr_target.clone(),
            pane_id: Some("w1:p1".into()),
            terminal_id: Some("term_a".into()),
            conversation: Some(session.into()),
            cli: "claude".into(),
            cli_version: "2.1.336 (Claude Code)".into(),
            process: Some(process),
        };
        store
            .update_run(&run.id, |r| {
                r.status = drover::state::RunStatus::Running;
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("term_a".into());
                r.agent_session = Some(session.into());
                r.exited_ms = Some(1);
                r.native_session = Some(drover::continuation::NativeSession { identity });
                r.tab_label = Some(format!("Launch tab [{}]", r.id));
                r.resume_tab_label = Some(format!("Launch tab [{}] resume req-old", r.id));
            })
            .unwrap();
        run.id
    };
    let shim = filesystem_fault_shim(dir.path());
    let h = start_with(
        &hub_dir,
        "demo",
        &[
            ("DYLD_INSERT_LIBRARIES", shim.to_str().unwrap()),
            ("TEST_FAIL_TAB_LABEL_SAVE", armed.to_str().unwrap()),
            ("TEST_FAIL_TAB_LABEL_NEEDLE", " resume req-new\""),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (st, preview) = post(
        &h,
        &cookie,
        &format!("/api/runs/{id}/continuations/preview"),
        r#"{"action":"resume"}"#,
    );
    assert_eq!(st, 200, "{preview}");
    let preview = preview["continuation_preview"].clone();
    assert_eq!(preview["action"], "resume", "{preview}");
    std::fs::write(&armed, "fail the resume label write").unwrap();
    let (st, v) = post(
        &h,
        &cookie,
        "/api/continuation-requests",
        &serde_json::json!({"request_id":"req-new","expected":preview}).to_string(),
    );
    assert_eq!(st, 200, "{v}");
    // A refused resume is recorded Failed, then the stopped run is restored.
    wait_until("the refused resume to settle", || {
        let state = json(&std::fs::read_to_string(state_file(&hub_dir)).unwrap());
        !armed.exists()
            && state["runs"][0]["status"] == "running"
            && state["runs"][0]["detail"]
                .as_str()
                .is_some_and(|d| d.contains("could not be saved"))
    });
    let state = json(&std::fs::read_to_string(state_file(&hub_dir)).unwrap());
    let run = &state["runs"][0];
    let stored: drover::state::Run = serde_json::from_value(run.clone()).unwrap();
    // The refused resume does not prove the agent never started: its earlier
    // conversation did run, so the run must not carry the never-started proof,
    // not even for a later failure.
    assert!(!stored.no_herdr_launch_attempt, "{run}");
    let mut failed = stored.clone();
    failed.status = drover::state::RunStatus::Failed;
    assert!(!failed.proven_never_started(), "{run}");
    assert_eq!(run["tab_label"], format!("Launch tab [{id}]"), "{run}");
    assert_eq!(
        run["resume_tab_label"],
        format!("Launch tab [{id}] resume req-old"),
        "{run}"
    );
    assert_eq!(count(&log, "tab create"), 0);
    assert_eq!(count(&log, "agent start"), 0);
    assert_eq!(count(&log, "agent resume"), 0);
}

#[test]
fn remote_tabs_carry_the_friendly_run_name_and_a_rename_leaves_them_alone() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "connected", |h| {
        h["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let mut ids = Vec::new();
    for kind in ["review", "design"] {
        let (st, v) = post(
            &r.hub,
            &r.cookie,
            &format!("/api/workstreams/{ws}/runs"),
            &serde_json::json!({"cwd":"/tmp","host":"linux","agent_kind":kind}).to_string(),
        );
        assert_eq!(st, 200, "{v}");
        ids.push(v["run"]["id"].as_str().unwrap().to_string());
        // A rename leaves the tab of a launch still in flight alone.
        wait_until("the remote run to be running", || {
            run_view(&r.hub, &r.cookie, ids.last().unwrap())["status"] == "running"
        });
    }
    let labels = created_tab_labels(&r.spoke_log);
    assert_eq!(
        labels,
        vec![
            format!("Review 1 [{}]", ids[0]),
            format!("Design 1 [{}]", ids[1])
        ]
    );
    // A later rename renames only this run's own recorded tab.
    assert_eq!(count(&r.spoke_log, "tab rename"), 0);
    let (st, _) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/runs/{}/name", ids[0]),
        r#"{"agent_kind":"review","custom_name":"Security audit"}"#,
    );
    assert_eq!(st, 200);
    assert_eq!(
        run_view(&r.hub, &r.cookie, &ids[0])["custom_name"],
        "Security audit"
    );
    wait_until("the tab rename after the reply", || {
        count(&r.spoke_log, "tab rename") == 1
    });
    let calls = std::fs::read_to_string(&r.spoke_log).unwrap();
    let renames: Vec<_> = calls.lines().filter(|l| l.contains("tab rename")).collect();
    assert_eq!(
        renames,
        [format!("demo tab rename w1:t9 Security audit [{}]", ids[0])],
        "{calls}"
    );
    assert_eq!(
        count(&r.spoke_log, "tab create"),
        2,
        "no other tab is created"
    );
}

#[test]
fn remote_tab_reconciliation_uses_the_recorded_run_cli_label() {
    // A run launched before the label was recorded has none, and is looked up
    // by its original `<cli> <run id>` label.
    let mut r = remote(&[("FAKE_HERDR_TAB_RESULT", "bad_output")]);
    wait_host(&r.hub, &r.cookie, "remote host connected", |host| {
        host["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (_, response) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = response["run"]["id"].as_str().unwrap();
    wait_until("ambiguous tab recorded", || {
        run_view(&r.hub, &r.cookie, id)["status"] == "unknown"
    });
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();

    // Seed an existing non-Claude run without expanding supported remote launches.
    let hub_dir = r._dir.path().join("hub");
    let mut store = open_store(&hub_dir);
    store
        .update_run(id, |run| {
            run.cli = "codex".into();
            run.tab_label = None;
            run.pane_id = None;
            run.terminal_id = None;
            run.detail = "Awaiting reconciler".into();
        })
        .unwrap();
    drop(store);
    let mut panes = json(&std::fs::read_to_string(&r.panes).unwrap());
    panes["tabs"][0]["label"] = serde_json::json!(format!("codex {id}"));
    write_pane_snapshot(&r.panes, panes.to_string()).unwrap();

    r.hub = start_remote_hub(&hub_dir, &r.spoke, &[]);
    r.cookie = login(&r.hub);
    wait_until("tab outcome reconciled after restart", || {
        run_view(&r.hub, &r.cookie, id)["detail"] != "Awaiting reconciler"
    });
    let run = run_view(&r.hub, &r.cookie, id);
    assert_eq!(run["pane_id"], "w1:p9", "{run}");
    assert_eq!(count(&r.spoke_log, "agent start"), 0);
}

#[test]
fn remote_tab_reconciliation_uses_the_recorded_label_after_the_run_is_renamed() {
    let mut r = remote(&[("FAKE_HERDR_TAB_RESULT", "bad_output")]);
    wait_host(&r.hub, &r.cookie, "remote host connected", |host| {
        host["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (_, response) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = response["run"]["id"].as_str().unwrap();
    wait_until("ambiguous tab recorded", || {
        run_view(&r.hub, &r.cookie, id)["status"] == "unknown"
    });
    let (st, _) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/runs/{id}/name"),
        r#"{"agent_kind":"none","custom_name":"Renamed after launch"}"#,
    );
    assert_eq!(st, 200);
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();

    let hub_dir = r._dir.path().join("hub");
    let mut store = open_store(&hub_dir);
    let recorded = store
        .data
        .runs
        .iter()
        .find(|run| run.id == id)
        .unwrap()
        .tab_label
        .clone()
        .expect("the launch recorded its tab label");
    assert!(recorded.starts_with("Agent 1 ["), "{recorded}");
    store
        .update_run(id, |run| {
            run.pane_id = None;
            run.terminal_id = None;
            run.detail = "Awaiting reconciler".into();
        })
        .unwrap();
    drop(store);
    let mut panes = json(&std::fs::read_to_string(&r.panes).unwrap());
    panes["tabs"][0]["label"] = serde_json::json!(recorded);
    write_pane_snapshot(&r.panes, panes.to_string()).unwrap();

    r.hub = start_remote_hub(&hub_dir, &r.spoke, &[]);
    r.cookie = login(&r.hub);
    wait_until("tab outcome reconciled after restart", || {
        run_view(&r.hub, &r.cookie, id)["detail"] != "Awaiting reconciler"
    });
    let run = run_view(&r.hub, &r.cookie, id);
    assert_eq!(run["pane_id"], "w1:p9", "{run}");
    assert_eq!(count(&r.spoke_log, "agent start"), 0);
}

#[test]
fn remote_tab_reconciliation_of_a_resume_uses_the_recorded_resume_label() {
    let mut r = remote(&[("FAKE_HERDR_TAB_RESULT", "bad_output")]);
    wait_host(&r.hub, &r.cookie, "remote host connected", |host| {
        host["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (_, response) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = response["run"]["id"].as_str().unwrap();
    wait_until("ambiguous tab recorded", || {
        run_view(&r.hub, &r.cookie, id)["status"] == "unknown"
    });
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();

    // The latest create was a resume: its tab carries the resume label, not the
    // launch label, and only that one is in Herdr.
    let hub_dir = r._dir.path().join("hub");
    let mut store = open_store(&hub_dir);
    let before = store
        .data
        .runs
        .iter()
        .find(|run| run.id == id)
        .unwrap()
        .clone();
    let launch_label = before
        .tab_label
        .clone()
        .expect("the launch recorded its label");
    let resume_label = format!("{launch_label} resume req-resume");
    let attempt: drover::continuation::Attempt = serde_json::from_value(serde_json::json!({
        "request_id": "req-resume",
        "preview": {
            "action": "resume",
            "run_id": id,
            "settings": before.launch.clone().unwrap(),
            "target": before.herdr_target.clone().unwrap(),
            "spoke_id": null,
            "exited_ms": null,
            "native_session": null,
            "method": ""
        },
        "result_run_id": id,
        "at_ms": 1,
        "previous_pane": null,
        "previous_terminal": null,
        "previous_completed_ms": null,
        "previous_reported_status": null,
        "previous_reported_ms": null
    }))
    .unwrap();
    store
        .update_run(id, |run| {
            run.continuations.push(attempt);
            run.resume_tab_label = Some(resume_label.clone());
            run.pane_id = None;
            run.terminal_id = None;
            run.detail = "Awaiting reconciler".into();
        })
        .unwrap();
    drop(store);
    let mut panes = json(&std::fs::read_to_string(&r.panes).unwrap());
    panes["tabs"][0]["label"] = serde_json::json!(resume_label);
    write_pane_snapshot(&r.panes, panes.to_string()).unwrap();

    r.hub = start_remote_hub(&hub_dir, &r.spoke, &[]);
    r.cookie = login(&r.hub);
    wait_until("tab outcome reconciled after restart", || {
        run_view(&r.hub, &r.cookie, id)["detail"] != "Awaiting reconciler"
    });
    let run = run_view(&r.hub, &r.cookie, id);
    assert_eq!(run["pane_id"], "w1:p9", "{run}");
    assert_eq!(count(&r.spoke_log, "agent start"), 0);
}

#[test]
fn confirmed_failure_and_unknown_outcome_are_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let no_tab = dir.path().join("no-tab");
    std::fs::create_dir(&no_tab).unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, no_tab.to_str().unwrap());
    assert_eq!(v["run"]["status"], "failed");
    assert!(v["run"]["detail"]
        .as_str()
        .unwrap()
        .contains("no such workspace"));
    drop(h);

    let dir2 = tempfile::tempdir().unwrap();
    let h = start_with(dir2.path(), "demo", &[("FAKE_HERDR_NOT_READY", "1")]);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir2.path().to_str().unwrap());
    assert_eq!(v["run"]["status"], "unknown");
    assert!(v["run"]["detail"]
        .as_str()
        .unwrap()
        .contains("Launch outcome unknown"));
    assert_eq!(
        v["run"]["pane_id"], "w1:p9",
        "the pane is kept so the owner can inspect it"
    );
}

#[test]
fn unavailable_herdr_fails_the_launch_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "ghost");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(v["run"]["status"], "failed");
    assert!(v["run"]["detail"]
        .as_str()
        .unwrap()
        .contains("no running herdr server"));
}

#[test]
fn adopt_tracks_a_running_pane_and_refuses_actions_once_it_is_reused() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, snapshot("term_a", "sess-1", "claude")).unwrap();
    let mut h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let adopt = |pane: &str| {
        post(
            &h,
            &cookie,
            &format!("/api/workstreams/{ws}/adopt"),
            &format!(r#"{{"pane_id":"{pane}"}}"#),
        )
    };

    // Refusals create no run.
    assert_eq!(adopt("w1:p2").0, 400); // no agent
    assert_eq!(adopt("w1:nope").0, 400); // no such pane
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/workstreams/ws_nope/adopt",
            r#"{"pane_id":"w1:p1"}"#
        )
        .0,
        400
    );

    let (st, v) = adopt("w1:p1");
    assert_eq!(st, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    assert_eq!(v["run"]["status"], "running");
    assert_eq!(v["run"]["adopted"], true);
    assert_eq!(v["run"]["terminal_id"], "term_a");
    assert_eq!(v["run"]["workstream_id"], ws.as_str());

    // The same live pane cannot be adopted twice.
    let (st, v) = adopt("w1:p1");
    assert_eq!(st, 400);
    assert!(
        v["error"].as_str().unwrap().contains("already tracked"),
        "{v}"
    );

    // Verified: controls are offered and focus reaches Herdr.
    let rv = run_view(&h, &cookie, &id);
    assert_eq!(rv["verification"]["state"], "verified");
    assert_eq!(rv["verification"]["controls"], serde_json::json!(["focus"]));
    assert_eq!(
        post(&h, &cookie, &format!("/api/runs/{id}/focus"), "").0,
        200
    );
    assert!(std::fs::read_to_string(&log)
        .unwrap()
        .contains("demo agent focus w1:p1"));

    // The run and its identity survive a hub restart.
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h2 = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie2 = login(&h2);
    let rv = run_view(&h2, &cookie2, &id);
    assert_eq!(rv["adopted"], true);
    assert_eq!(rv["verification"]["state"], "verified");

    // Same pane ID, new terminal: reused. No controls, and focus is refused
    // without reaching Herdr. The occupant reports no conversation, because the
    // hub follows a new terminal that has this run's conversation (Herdr
    // renumbered it) or a new one in the same folder (the work carried on).
    let mut stranger = json(&snapshot("term_other", "sess-1", "claude"));
    stranger["result"]["panes"][0]
        .as_object_mut()
        .unwrap()
        .remove("agent_session");
    let mut other = stranger.clone();
    other["result"]["panes"][0]["agent_status"] = serde_json::json!("blocked");
    write_pane_snapshot(&panes, other.to_string()).unwrap();
    let before = std::fs::read_to_string(&log)
        .unwrap()
        .matches("agent focus")
        .count();
    let rv = run_view(&h2, &cookie2, &id);
    assert_eq!(rv["verification"]["state"], "reused");
    assert_eq!(
        rv["native_blocked"], false,
        "a reused pane is not this run’s native request"
    );
    assert_eq!(rv["verification"]["controls"], serde_json::json!([]));
    let (st, v) = post(&h2, &cookie2, &format!("/api/runs/{id}/focus"), "");
    assert_eq!(st, 400);
    assert!(v["error"].as_str().unwrap().contains("refused"), "{v}");

    // The agent left the pane: unverified. The pane vanished: gone.
    write_pane_snapshot(&panes, snapshot("term_a", "sess-1", "codex")).unwrap();
    assert_eq!(
        run_view(&h2, &cookie2, &id)["verification"]["state"],
        "unverified"
    );
    write_pane_snapshot(&panes, r#"{"result":{"panes":[]}}"#).unwrap();
    assert_eq!(
        run_view(&h2, &cookie2, &id)["verification"]["state"],
        "gone"
    );
    assert_eq!(
        post(&h2, &cookie2, &format!("/api/runs/{id}/focus"), "").0,
        400
    );
    let after = std::fs::read_to_string(&log)
        .unwrap()
        .matches("agent focus")
        .count();
    assert_eq!(before, after, "refused focuses never reach Herdr");

    // Once the old pane is reused, the new occupant can be adopted as its own run.
    write_pane_snapshot(&panes, stranger.to_string()).unwrap();
    let ws2 = format!("/api/workstreams/{ws}/adopt");
    let (st, v) = post(&h2, &cookie2, &ws2, r#"{"pane_id":"w1:p1"}"#);
    assert_eq!(st, 200, "{v}");
    assert_ne!(v["run"]["id"], id.as_str());
}

/// ADR 0006: the same pane, terminal and CLI on a new conversation is adopted
/// in place; the old run is archived and linked, and nothing is repeated.
#[test]
fn a_cleared_conversation_is_adopted_in_place_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, snapshot("term_a", "sess-1", "claude")).unwrap();
    let env = [
        ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
    ];
    let mut h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (st, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/adopt"),
        r#"{"pane_id":"w1:p1"}"#,
    );
    assert_eq!(st, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_string();

    write_pane_snapshot(&panes, snapshot("term_a", "sess-2", "claude")).unwrap();
    let next = poll_until_every(
        "the old run to be replaced by a new run",
        Duration::from_secs(15),
        Duration::from_millis(100),
        || {
            let old = run_view(&h, &cookie, &id);
            match old["replaced_by"].as_str() {
                Some(n) => {
                    assert!(old["archived_ms"].is_number(), "{old}");
                    Ok(run_view(&h, &cookie, n))
                }
                None => Err(old),
            }
        },
    );
    assert_eq!(next["replaces"], id.as_str(), "the old run was replaced");
    assert_eq!(next["workstream_id"], ws.as_str());
    assert_eq!(next["adopted"], true);
    assert_eq!(next["agent_session"], "sess-2");
    assert_eq!(next["verification"]["state"], "verified");
    assert_eq!(
        next["verification"]["controls"],
        serde_json::json!(["focus"])
    );
    let next_id = next["id"].as_str().unwrap().to_string();

    // A launched session's bridge keeps the old run ID across `/clear`.
    let socket = hub_socket(dir.path());
    let mut bridge = McpClient::from_command(
        env!("CARGO_BIN_EXE_drover"),
        &[
            "mcp".into(),
            "--socket".into(),
            socket.to_str().unwrap().into(),
            "--run".into(),
            id.clone(),
        ],
    );
    let (failed, text) = bridge.tool(
        "drover_work",
        serde_json::json!({"repository":"o/r","branch":"b","intent":"claim"}),
    );
    assert!(!failed, "{text}");
    let (failed, text) = bridge.tool(
        "drover_report_status",
        serde_json::json!({"message":"After the clear"}),
    );
    assert!(!failed, "{text}");
    assert_eq!(
        run_view(&h, &cookie, &next_id)["reported_status"],
        "After the clear"
    );
    bridge.tool_send(
        "drover_ask_question",
        serde_json::json!({"question":"Go on?"}),
    );
    let question = wait_for_question(&h, &cookie);
    assert_eq!(question["run_id"], next_id.as_str());
    let answer = format!("/api/questions/{}/answer", question["id"].as_str().unwrap());
    assert_eq!(post(&h, &cookie, &answer, r#"{"answer":"yes"}"#).0, 200);
    let reply = bridge.recv();
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    poll_until("the answer to be delivered", || {
        let all = questions(&h, &cookie);
        match all[0]["status"].as_str() {
            Some("delivered") => Ok(()),
            _ => Err(all),
        }
    });
    drop(bridge);

    // A hub restart finds both runs, replaces nothing again and adds no run.
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h2 = start_with(dir.path(), "demo", &env);
    let cookie2 = login(&h2);
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert_eq!(
        run_view(&h2, &cookie2, &id)["replaced_by"],
        next_id.as_str()
    );
    let runs = get(&h2, &cookie2, "/api/run-summaries/v1")["runs"].clone();
    assert_eq!(runs.as_array().unwrap().len(), 2, "{runs}");
    let log = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        !log.contains("pane close"),
        "the replacement closes no pane"
    );
}

#[test]
fn adopt_refuses_a_non_claude_agent() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, snapshot("term_a", "s", "codex")).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (st, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/adopt"),
        r#"{"pane_id":"w1:p1"}"#,
    );
    assert_eq!(st, 400);
    assert!(
        v["error"].as_str().unwrap().contains("only Claude Code"),
        "{v}"
    );
}

#[test]
fn launch_preserves_trailing_spaces_in_an_absolute_checkout_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("checkout")).unwrap();
    let checkout = dir.path().join("checkout ");
    std::fs::create_dir(&checkout).unwrap();
    let log = dir.path().join("calls");
    let hub = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&hub);
    let ws = workstream(&hub, &cookie);
    let cwd = checkout.to_str().unwrap();
    let (status, response) = launch(&hub, &cookie, &ws, cwd);
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["run"]["cwd"], cwd);
    wait_until("Herdr launch using the exact path", || {
        count(
            &log,
            &format!("tab create --workspace w2 --cwd {cwd} --label"),
        ) == 1
    });
}

#[test]
fn fallback_tab_directory_is_rejected_before_agent_start() {
    let dir = tempfile::tempdir().unwrap();
    let intended = dir.path().join("checkout");
    let wrong = dir.path().join("fallback");
    std::fs::create_dir(&intended).unwrap();
    std::fs::create_dir(&wrong).unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_TAB_CWD", wrong.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, response) = launch(&h, &cookie, &ws, intended.to_str().unwrap());
    let id = response["run"]["id"].as_str().unwrap();
    let run = settled_run(&h, &cookie, id);
    assert_eq!(run["status"], "failed", "{run}");
    assert!(
        run["detail"].as_str().unwrap().contains("fallback"),
        "{run}"
    );
    assert_eq!(count(&log, "agent start"), 0);
    assert_eq!(count(&log, "tab close w1:t9"), 1);
}

#[test]
fn busy_shell_refusal_marks_the_run_failed() {
    let dir = tempfile::tempdir().unwrap();
    let h = start_with(dir.path(), "demo", &[("FAKE_HERDR_PANE_BUSY", "1")]);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let run = settled_run(&h, &cookie, id);
    assert_eq!(run["status"], "failed", "{run}");
    assert!(run["detail"]
        .as_str()
        .unwrap()
        .contains("not an available shell"));
}

/// Wait until a launching run leaves `launching`, and return that view.
fn settled_run(h: &Hub, cookie: &str, id: &str) -> serde_json::Value {
    poll_until_every(
        "the run to leave launching",
        Duration::from_secs(10),
        Duration::from_millis(20),
        || {
            let run = run_view(h, cookie, id);
            if run["status"] != "launching" {
                Ok(run)
            } else {
                Err(run)
            }
        },
    )
}

fn line_limit_refusal_settles(h: &Hub, cookie: &str, id: &str) -> serde_json::Value {
    settled_run(h, cookie, id)
}

#[test]
fn line_limit_refusal_marks_failed_and_offers_launch_again() {
    let dir = tempfile::tempdir().unwrap();
    let h = start_with(dir.path(), "demo", &[("FAKE_HERDR_LINE_LIMIT", "1")]);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let run = line_limit_refusal_settles(&h, &cookie, id);
    assert_eq!(run["status"], "failed", "{run}");
    assert!(
        run["detail"].as_str().unwrap().contains("canonical mode"),
        "{run}"
    );
    assert!(
        !run["detail"]
            .as_str()
            .unwrap()
            .contains("Launch outcome unknown"),
        "{run}"
    );
    let continuations = get(&h, &cookie, &format!("/api/runs/{id}/continuations"));
    assert_eq!(
        continuations["continuation"]["launch_again"]["enabled"], true,
        "{continuations}"
    );
}

#[test]
fn an_agent_started_in_the_leftover_tab_blocks_archive_after_a_line_limit_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes.json");
    let idle = r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9"}]}}"#;
    write_pane_snapshot(&panes, idle).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LINE_LIMIT", "1"),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let run = line_limit_refusal_settles(&h, &cookie, id);
    assert_eq!(run["status"], "failed", "{run}");
    // The tab shows no agent: Launch again stays offered.
    let continuations = get(&h, &cookie, &format!("/api/runs/{id}/continuations"));
    assert_eq!(
        continuations["continuation"]["launch_again"]["enabled"], true,
        "{continuations}"
    );
    // Someone starts an agent in the leftover idle shell.
    write_pane_snapshot(
        &panes,
        r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9","agent":"claude","agent_status":"working","agent_session":{"value":"other"}}]}}"#,
    )
    .unwrap();
    let continuations = get(&h, &cookie, &format!("/api/runs/{id}/continuations"));
    assert_eq!(
        continuations["continuation"]["launch_again"]["enabled"], false,
        "{continuations}"
    );
    let (status, body) = post(
        &h,
        &cookie,
        &format!("/api/runs/{id}/archive"),
        r#"{"anyway":true}"#,
    );
    assert_ne!(
        status, 200,
        "a live agent pane must not be archived: {body}"
    );
}

#[test]
fn a_normal_claude_launch_stays_under_the_terminal_line_limit() {
    // Synthetic: the fixture refuses a submitted line over 1024 bytes, as a
    // canonical-mode terminal does. The default Claude command used to be 1,138+ bytes.
    let dir = tempfile::tempdir().unwrap();
    let h = start_with(dir.path(), "demo", &[("FAKE_HERDR_LINE_LIMIT", "enforce")]);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let run = line_limit_refusal_settles(&h, &cookie, id);
    assert_eq!(run["status"], "running", "{run}");
}

#[test]
fn an_oversized_launch_command_is_refused_before_any_herdr_launch_call() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    // The state directory path appears twice on the Claude command line.
    let mut state = dir.path().to_path_buf();
    while state.as_os_str().len() < 700 {
        state.push("d".repeat(100));
    }
    std::fs::create_dir_all(&state).unwrap();
    let socket = hub_socket(dir.path());
    let h = start_args(
        &state,
        "demo",
        FAKE_HERDR,
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
        &["--socket".into(), socket.to_str().unwrap().into()],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let run = line_limit_refusal_settles(&h, &cookie, id);
    assert_eq!(run["status"], "failed", "{run}");
    assert!(
        run["detail"]
            .as_str()
            .unwrap()
            .contains("nothing was sent to Herdr"),
        "{run}"
    );
    for call in ["tab create", "agent start", "pane run", "agent prompt"] {
        assert_eq!(count(&log, call), 0, "{call}");
    }
}

#[test]
fn a_lost_reply_after_a_line_limit_refusal_reconciles_to_failed() {
    let r = remote(&[
        ("FAKE_HERDR_LINE_LIMIT", "1"),
        ("FAKE_HERDR_START_DELAY", "3"),
    ]);
    wait_host(&r.hub, &r.cookie, "remote connected", |v| {
        v["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (st, v) = remote_launch(&r.hub, &r.cookie, &ws, r._dir.path().to_str().unwrap());
    assert_eq!(st, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("start attempted on spoke", || {
        count(&r.spoke_log, "agent start") == 1
    });
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_until("lost start unknown", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "unknown"
    });
    let journal_path = r._dir.path().join("spoke/journal.json");
    wait_until("durable line-limit refusal", || {
        std::fs::read(&journal_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .is_some_and(|j| j[format!("{id}:start")]["reply"]["ok"] == false)
    });
    std::fs::remove_file(&r.down).unwrap();
    wait_until("refusal reconciles to failed", || {
        let v = run_view(&r.hub, &r.cookie, &id);
        v["status"] == "failed"
            && v["detail"]
                .as_str()
                .is_some_and(|d| d.contains("canonical mode"))
    });
    assert_eq!(count(&r.spoke_log, "agent start"), 1);
}

#[test]
fn an_ordinary_start_failure_stays_launch_outcome_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let h = start_with(dir.path(), "demo", &[("FAKE_HERDR_NOT_READY", "1")]);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let run = line_limit_refusal_settles(&h, &cookie, id);
    assert_eq!(run["status"], "unknown", "{run}");
    assert!(run["detail"]
        .as_str()
        .unwrap()
        .contains("Launch outcome unknown"));
    let continuations = get(&h, &cookie, &format!("/api/runs/{id}/continuations"));
    assert_eq!(
        continuations["continuation"]["launch_again"]["enabled"], false,
        "{continuations}"
    );
}

#[test]
fn trust_actions_accept_the_wrapped_physical_checkout_path() {
    let dir = tempfile::tempdir().unwrap();
    let checkout = dir.path().join("physical-checkout");
    std::fs::create_dir(&checkout).unwrap();
    let link = dir.path().join("alias");
    std::os::unix::fs::symlink(&checkout, &link).unwrap();
    let canonical = checkout.canonicalize().unwrap();
    let path = canonical.to_str().unwrap();
    let (part, rest) = path.split_at(path.len() - 8);
    let trust = dir.path().join("trust");
    std::fs::write(
        &trust,
        format!("Accessing workspace:\n\n {part}\n {rest}\n\n"),
    )
    .unwrap();
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude"}]}"#).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_TRUST", trust.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":link}).to_string(),
    );
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let mut run = serde_json::Value::Null;
    wait_until("trust dialog on the aliased checkout", || {
        run = run_view(&h, &cookie, id);
        run["awaiting_owner"] == "trust_folder"
    });
    assert!(run["trust_request_id"].is_string(), "{run}");
}

#[test]
fn trust_dialog_holds_the_launch_for_the_owner_instead_of_failing_it() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    let trust = dir.path().join("trust-dialog");
    let panes = dir.path().join("panes.json");
    std::fs::write(&trust, "").unwrap();
    write_pane_snapshot(
        &panes,
        r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9","agent":"claude"}]}}"#,
    )
    .unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_TRUST", trust.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let cwd = dir.path().to_str().unwrap();
    let (st, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({ "cwd": cwd }).to_string(),
    );
    assert_eq!(st, 200);
    let id = v["run"]["id"].as_str().unwrap().to_string();

    // The run is waiting for the owner, not failed, and its pane can be opened.
    let run = poll_until("the run to wait for the owner", || {
        let r = run_view(&h, &cookie, &id);
        if r["awaiting_owner"].is_null() {
            Err(r)
        } else {
            Ok(r)
        }
    });
    assert_eq!(run["status"], "launching");
    assert_eq!(run["awaiting_owner"], "trust_folder");
    assert!(
        run["detail"]
            .as_str()
            .unwrap()
            .starts_with("Waiting for owner: Claude Code asks whether to trust"),
        "{run}"
    );
    assert_eq!(run["verification"]["state"], "verified");
    assert_eq!(run["verification"]["controls"][0], "focus");
    let (st, _) = post(&h, &cookie, &format!("/api/runs/{id}/focus"), "");
    assert_eq!(st, 200);

    // The owner answers in the pane; Drover notices and finishes the launch.
    std::fs::remove_file(&trust).unwrap();
    let run = poll_until_every(
        "the launch to finish",
        Duration::from_secs(15),
        Duration::from_millis(100),
        || {
            let r = run_view(&h, &cookie, &id);
            if r["status"] != "launching" {
                Ok(r)
            } else {
                Err(r)
            }
        },
    );
    assert_eq!(run["status"], "running", "{run}");
    assert!(run["awaiting_owner"].is_null());
    assert_eq!(run["detail"], "Claude Code is ready");
}

#[test]
fn a_launch_waits_for_claude_to_start_after_the_trust_dialog_closes() {
    let dir = tempfile::tempdir().unwrap();
    let trust = dir.path().join("trust-dialog");
    let panes = dir.path().join("panes.json");
    let with_agent = r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9","agent":"claude"}]}}"#;
    let without_agent = r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9"}]}}"#;
    std::fs::write(&trust, "").unwrap();
    write_pane_snapshot(&panes, with_agent).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_TRUST", trust.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({ "cwd": dir.path().to_str().unwrap() }).to_string(),
    );
    let id = v["run"]["id"].as_str().unwrap().to_string();
    poll_until("the run to wait for the owner", || {
        let r = run_view(&h, &cookie, &id);
        if r["awaiting_owner"].is_null() {
            Err(r)
        } else {
            Ok(())
        }
    });

    // The dialog closes but Herdr does not report Claude Code yet: keep waiting.
    write_pane_snapshot(&panes, without_agent).unwrap();
    std::fs::remove_file(&trust).unwrap();
    std::thread::sleep(Duration::from_millis(3500));
    let run = run_view(&h, &cookie, &id);
    assert_eq!(run["status"], "launching", "{run}");

    // Once Herdr reports Claude Code, the run is running.
    write_pane_snapshot(&panes, with_agent).unwrap();
    let run = poll_until_every(
        "the launch to finish",
        Duration::from_secs(15),
        Duration::from_millis(100),
        || {
            let r = run_view(&h, &cookie, &id);
            if r["status"] != "launching" {
                Ok(r)
            } else {
                Err(r)
            }
        },
    );
    assert_eq!(run["status"], "running", "{run}");
}

#[test]
fn adopting_an_unknown_local_launch_recovers_its_live_pane() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("hub");
    std::fs::create_dir(&state).unwrap();
    let mut store = open_store(&state);
    let p = store.create_project("P").unwrap();
    let w = store.create_workstream(&p.id, "W").unwrap();
    let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    store
        .update_run(&run.id, |r| {
            r.status = drover::state::RunStatus::Unknown;
            r.pane_id = Some("w1:p9".into());
            r.terminal_id = Some("term_new".into());
        })
        .unwrap();
    drop(store);
    let panes = dir.path().join("panes");
    write_pane_snapshot(&panes, r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","agent":"claude","agent_session":"live","agent_status":"working"}]}"#).unwrap();
    let h = start_with(
        &state,
        "demo",
        &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
    );
    let c = login(&h);
    let (status, reply) = post(
        &h,
        &c,
        &format!("/api/workstreams/{}/adopt", w.id),
        r#"{"pane_id":"w1:p9"}"#,
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["run"]["status"], "running");
    assert_eq!(
        run_view(&h, &c, reply["run"]["id"].as_str().unwrap())["verification"]["state"],
        "verified"
    );
}

#[test]
fn adopting_a_pane_mid_launch_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes.json");
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_START_DELAY", "4"),
        ],
    );
    let c = login(&h);
    let w = workstream(&h, &c);
    let (status, run) = post(
        &h,
        &c,
        &format!("/api/workstreams/{w}/runs"),
        r#"{"cwd":"/tmp"}"#,
    );
    assert_eq!(status, 200);
    let id = run["run"]["id"].as_str().unwrap();
    wait_until("agent start in flight", || count(&log, "agent start") == 1);
    assert_eq!(run_view(&h, &c, id)["status"], "launching");
    write_pane_snapshot(&panes, r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"launch-conversation","agent_status":"working","focused":false}]}"#).unwrap();
    let (status, reply) = post(
        &h,
        &c,
        &format!("/api/workstreams/{w}/adopt"),
        r#"{"pane_id":"w1:p9"}"#,
    );
    assert_eq!(status, 400, "{reply}");
    assert!(reply["error"].as_str().unwrap().contains("already tracked"));
    assert_eq!(
        get(&h, &c, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn remote_reconciliation_preserves_the_specific_start_failure() {
    let r = remote(&[("FAKE_HERDR_NOT_READY", "1")]);
    wait_host(&r.hub, &r.cookie, "remote connected", |h| {
        h["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (_, reply) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = reply["run"]["id"].as_str().unwrap();
    wait_until("unknown start", || {
        run_view(&r.hub, &r.cookie, id)["status"] == "unknown"
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let run = run_view(&r.hub, &r.cookie, id);
        assert!(
            run["detail"].as_str().unwrap().contains("agent is blocked"),
            "start diagnosis lost: {run}"
        );
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn startup_resumes_only_never_attempted_first_prompts_with_recorded_native_identity() {
    use drover::state::{InputOutcome, RunStatus, Store};
    let cases = [
        (None, Some("recorded"), "recorded", true),
        (
            Some(InputOutcome::Sending),
            Some("recorded"),
            "recorded",
            false,
        ),
        (
            Some(InputOutcome::Submitted),
            Some("recorded"),
            "recorded",
            false,
        ),
        (
            Some(InputOutcome::DeliveryUnknown),
            Some("recorded"),
            "recorded",
            false,
        ),
        (
            Some(InputOutcome::Confirmed),
            Some("recorded"),
            "recorded",
            false,
        ),
        (
            Some(InputOutcome::Conflicted),
            Some("recorded"),
            "recorded",
            false,
        ),
        (None, None, "unproven", false),
        (None, Some("recorded"), "replacement", false),
    ];
    for (outcome, recorded, observed, should_submit) in cases {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let panes = dir.path().join("panes");
        write_pane_snapshot(&panes,serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":observed,"agent_status":"idle"}]}).to_string()).unwrap();
        let mut store = Store::open(state_file(dir.path())).unwrap();
        let p = store.create_project("P").unwrap();
        let ws = store.create_workstream(&p.id, "W").unwrap();
        store
            .configure_project(
                &p.id,
                Some("local".into()),
                [("local".into(), dir.path().to_str().unwrap().into())].into(),
            )
            .unwrap();
        let workflow = store
            .save_workflow(
                &p.id,
                None,
                drover::workflow::WorkflowFields {
                    name: "Frozen task".into(),
                    instructions: "Original frozen instructions".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        let options = drover::workflow::LaunchOptions {
            workflow_id: workflow.id.clone(),
            prompt: "Exact original task".into(),
            ..Default::default()
        };
        let expected = drover::workflow::resolve(&store.data, &ws.id, &options).unwrap();
        let frozen = expected.final_prompt.clone();
        let (run, _) = store
            .create_workflow_run("startup-first-prompt", expected, "demo", &options)
            .unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.pane_id = Some("w1:p9".into());
                r.terminal_id = Some("term_new".into());
                r.agent_session = recorded.map(str::to_string);
                r.launch_prompt_outcome = outcome;
            })
            .unwrap();
        // The persisted confirmation owns the old task even after its workflow changes.
        store
            .save_workflow(
                &p.id,
                Some(&workflow.id),
                drover::workflow::WorkflowFields {
                    name: "Edited task".into(),
                    instructions: "Must never replace the original".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        drop(store);
        let envs = [
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ];
        let mut h = start_with(dir.path(), "demo", &envs);
        let cookie = login(&h);
        if should_submit {
            wait_until("startup first prompt", || {
                run_view(&h, &cookie, &run.id)["launch_prompt_outcome"] == "submitted"
            });
            assert_eq!(count(&log, "agent prompt"), 1);
            let calls = std::fs::read_to_string(&log).unwrap();
            assert!(calls.contains(&frozen));
            assert!(!calls.contains("Must never replace"));
            h.child.kill().unwrap();
            h.child.wait().unwrap();
            drop(h);
            h = start_with(dir.path(), "demo", &envs);
            let cookie = login(&h);
            assert_eq!(
                run_view(&h, &cookie, &run.id)["launch_prompt_outcome"],
                "submitted"
            );
        }
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(
            count(&log, "agent prompt"),
            usize::from(should_submit),
            "{outcome:?}/{recorded:?}/{observed}"
        );
        assert_eq!(count(&log, "tab create"), 0);
        assert_eq!(count(&log, "agent start"), 0);
    }
}
