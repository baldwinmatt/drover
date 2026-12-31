use crate::common::*;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::Command;
use std::time::Duration;

#[test]
fn workstream_history_is_scoped_private_restartable_and_independent_of_ledger_health() {
    use drover::ledger::LedgerEvent;
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("History project").unwrap();
    let ws = store.create_workstream(&project.id, "History").unwrap();
    let other = store.create_workstream(&project.id, "Other").unwrap();
    drop(store);
    let entry = |id: &str, workstream: &str, kind: &str, at_ms: u64| LedgerEvent {
        auto_close: None,
        run_name: None,
        agent_kind: None,
        id: id.into(),
        at_ms,
        kind: kind.into(),
        actor: "PRIVATE_ACTOR".into(),
        project_id: Some(project.id.clone()),
        project_name: Some("History project".into()),
        workstream_id: Some(workstream.into()),
        workstream_name: None,
        run_id: Some("run_historical".into()),
        artifact_id: Some("artifact_historical".into()),
        reference: Some("PRIVATE_REFERENCE".into()),
        outcome: Some("PRIVATE_QUESTION_AND_ANSWER".into()),
        push: None,
        status_parts: None,
    };
    let ledger = ledger_file(dir.path());
    let entries = [
        entry("asked", &ws.id, "question_asked", 1),
        entry("report1", &ws.id, "status_reported", 2),
        entry("report2", &ws.id, "artifact_reported", 3),
        entry("answered", &ws.id, "question_answered", 4),
        entry("OTHER_WORKSTREAM", &other.id, "question_answered", 999),
    ];
    std::fs::write(
        &ledger,
        entries
            .iter()
            .map(|e| serde_json::to_string(e).unwrap() + "\n")
            .collect::<String>(),
    )
    .unwrap();
    let mut hub = start(dir.path(), "demo");
    let host = format!("127.0.0.1:{}", hub.port);
    let path = format!("/api/workstreams/{}/history", ws.id);
    assert_eq!(req(hub.port, "GET", &path, &host, None, None).0, 401);
    let cookie = login(&hub);
    let value = get(&hub, &cookie, &path);
    assert_eq!(value["history"]["status"], "ready");
    let history = value["history"]["entries"].as_array().unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0]["label"], "Agent question answered");
    assert_eq!(history[1]["report_count"], 2);
    assert_eq!(history[2]["label"], "Agent question asked");
    assert!(!value.to_string().contains("PRIVATE"));
    assert!(!value.to_string().contains("OTHER_WORKSTREAM"));
    assert_eq!(
        get(&hub, &cookie, "/api/workstreams/unknown/history")["ok"],
        false
    );
    hub.child.kill().unwrap();
    hub.child.wait().unwrap();
    let hub = start(dir.path(), "demo");
    let cookie = login(&hub);
    let mut restarted = get(&hub, &cookie, &path);
    let mut expected = value.clone();
    fn strip_cursors(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(fields) => {
                fields.retain(|key, _| !key.ends_with("_cursor"));
                for value in fields.values_mut() {
                    strip_cursors(value);
                }
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    strip_cursors(value);
                }
            }
            _ => {}
        }
    }
    strip_cursors(&mut restarted);
    strip_cursors(&mut expected);
    assert_eq!(restarted, expected);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&ledger)
        .unwrap()
        .write_all(b"{\"unfinished\":")
        .unwrap();
    let partial = get(&hub, &cookie, &path);
    assert_eq!(partial["history"]["status"], "incomplete");
    let mut partial_entries = partial["history"]["entries"].clone();
    let mut expected_entries = value["history"]["entries"].clone();
    strip_cursors(&mut partial_entries);
    strip_cursors(&mut expected_entries);
    assert_eq!(partial_entries, expected_entries);
    std::fs::remove_file(&ledger).unwrap();
    assert_eq!(get(&hub, &cookie, &path)["history"]["status"], "missing");
    std::fs::create_dir(&ledger).unwrap();
    assert_eq!(
        get(&hub, &cookie, &path)["history"]["status"],
        "unavailable"
    );
    assert_eq!(get(&hub, &cookie, "/api/overview")["ok"], true);
}

#[test]
fn fifo_ledger_keeps_owner_controls_and_restart_responsive_without_losing_events() {
    fn bounded(hub: &Hub, cookie: &str, method: &str, path: &str, body: &str) -> serde_json::Value {
        let mut socket = TcpStream::connect(("127.0.0.1", hub.port)).unwrap();
        // A hang guard, not a latency budget: an open of the FIFO that blocks
        // never returns, so any bound tells it from a slow machine.
        socket
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        write!(socket,"{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: {cookie}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",hub.port,body.len()).unwrap();
        let mut response = String::new();
        socket
            .read_to_string(&mut response)
            .expect("owner action blocked on nonregular ledger");
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200"), "{response}");
        json(body)
    }
    let dir = tempfile::tempdir().unwrap();
    let mut hub = start(dir.path(), "demo");
    let cookie = login(&hub);
    let (_, project) = post(&hub, &cookie, "/api/projects", r#"{"name":"FIFO history"}"#);
    let (_, ws) = post(
        &hub,
        &cookie,
        &format!(
            "/api/projects/{}/workstreams",
            project["project"]["id"].as_str().unwrap()
        ),
        r#"{"name":"Owner controls"}"#,
    );
    let id = ws["workstream"]["id"].as_str().unwrap();
    let ledger = ledger_file(dir.path());
    std::fs::remove_file(&ledger).unwrap();
    assert!(Command::new("mkfifo")
        .arg(&ledger)
        .status()
        .unwrap()
        .success());
    bounded(
        &hub,
        &cookie,
        "POST",
        &format!("/api/workstreams/{id}/priority"),
        r#"{"priority":"now"}"#,
    );
    assert_eq!(
        bounded(&hub, &cookie, "GET", "/api/overview", "")["workstreams"][0]["priority"],
        "now"
    );
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state_file(dir.path())).unwrap()).unwrap();
    assert!(state["ledger_outbox"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "priority_changed"));
    hub.child.kill().unwrap();
    hub.child.wait().unwrap();
    let mut hub = start(dir.path(), "demo");
    let cookie = login(&hub);
    assert_eq!(
        bounded(&hub, &cookie, "GET", "/api/overview", "")["workstreams"][0]["priority"],
        "now"
    );
    assert_eq!(
        bounded(
            &hub,
            &cookie,
            "GET",
            &format!("/api/workstreams/{id}/history"),
            ""
        )["history"]["status"],
        "unavailable"
    );
    hub.child.kill().unwrap();
    hub.child.wait().unwrap();
    std::fs::remove_file(&ledger).unwrap();
    let hub = start(dir.path(), "demo");
    let cookie = login(&hub);
    let history = bounded(
        &hub,
        &cookie,
        "GET",
        &format!("/api/workstreams/{id}/history"),
        "",
    );
    assert!(history["history"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["label"] == "Priority changed to now"));
}

#[test]
fn state_and_ledger_sync_parent_directories() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let log = dir.path().join("directory-syncs");
    let state = dir.path().join("hub");
    let h = start_with(
        &state,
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
            ("TEST_DIR_SYNC_LOG", log.to_str().unwrap()),
        ],
    );
    let c = login(&h);
    workstream(&h, &c);
    let before = count(&log, "directory sync");
    assert!(
        before >= 3,
        "state saves and first ledger creation must sync their parent; got {before}"
    );
    let id = get(&h, &c, "/api/ledger")["events"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        post(&h, &c, &format!("/api/ledger/{id}/delete"), "{}").0,
        200
    );
    assert!(
        count(&log, "directory sync") > before,
        "the ledger tombstone append must sync its parent"
    );
}

#[test]
fn unrelated_saves_never_touch_the_ledger_after_a_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("P").unwrap();
    let event = store.ledger_events().unwrap().remove(0);
    store.delete_ledger_event(&event.id).unwrap();
    let ledger = std::fs::read(ledger_file(dir.path())).unwrap();
    store
        .configure_project(&project.id, None, Default::default())
        .unwrap();
    assert_eq!(std::fs::read(ledger_file(dir.path())).unwrap(), ledger);
}

#[test]
fn malformed_ledger_count_is_exposed_to_api_and_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("hub");
    let hub = start(&state, "demo");
    let cookie = login(&hub);
    let ledger = ledger_file(&state);
    std::fs::write(&ledger, b"broken record\n").unwrap();
    assert_eq!(get(&hub, &cookie, "/api/ledger")["skipped_records"], 1);
    let recovered = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["recover", "--ledger"])
        .arg(&ledger)
        .output()
        .unwrap();
    assert!(recovered.status.success());
    assert_eq!(
        json(std::str::from_utf8(&recovered.stdout).unwrap())["skipped_records"],
        1
    );
    assert_eq!(std::fs::read(&ledger).unwrap(), b"broken record\n");
}

#[test]
fn a_deletion_survives_losing_state_json_and_recover_honours_it() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("hub");
    let mut h = start(&state, "demo");
    let c = login(&h);
    assert_eq!(
        post(&h, &c, "/api/projects", r#"{"name":"Hidden project"}"#).0,
        200
    );
    let id = get(&h, &c, "/api/ledger")["events"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, reply) = post(&h, &c, &format!("/api/ledger/{id}/delete"), "{}");
    assert_eq!(status, 200, "{reply}");
    assert!(reply.get("purge_pending").is_none(), "{reply}");
    assert!(get(&h, &c, "/api/ledger")["events"]
        .as_array()
        .unwrap()
        .is_empty());
    // Delete hides; the ledger keeps the text and only grows.
    let ledger = std::fs::read_to_string(ledger_file(&state)).unwrap();
    assert!(ledger.contains("Hidden project"), "{ledger}");
    assert!(
        ledger.contains(&format!("\"deleted\":\"{id}\"")),
        "{ledger}"
    );
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    std::fs::remove_file(state_file(&state)).unwrap();
    h = start(&state, "demo");
    let c = login(&h);
    assert!(get(&h, &c, "/api/ledger")["events"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(get(&h, &c, "/api/ledger")["skipped_records"], 0);
    let recovered = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["recover", "--ledger"])
        .arg(ledger_file(&state))
        .output()
        .unwrap();
    assert!(recovered.status.success());
    assert!(!String::from_utf8_lossy(&recovered.stdout).contains("Hidden project"));
}

#[test]
fn a_real_directory_sync_failure_keeps_the_priority_change_and_reports_unconfirmed_durability() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let armed = dir.path().join("directory-fault");
    let state = dir.path().join("hub");
    let env = [
        (
            if cfg!(target_os = "macos") {
                "DYLD_INSERT_LIBRARIES"
            } else {
                "LD_PRELOAD"
            },
            shim.to_str().unwrap(),
        ),
        ("TEST_FAIL_DIR_SYNC", armed.to_str().unwrap()),
    ];
    let mut h = start_with(&state, "demo", &env);
    let c = login(&h);
    let w = workstream(&h, &c);
    std::fs::write(&armed, "fail directory syncs").unwrap();
    let (status, reply) = post(
        &h,
        &c,
        &format!("/api/workstreams/{w}/priority"),
        r#"{"priority":"now"}"#,
    );
    assert_eq!(
        status, 200,
        "the rename landed, so the change is kept: {reply}"
    );
    let overview = get(&h, &c, "/api/overview");
    assert_eq!(overview["workstreams"][0]["priority"], "now");
    assert!(
        overview["ledger_error"]
            .as_str()
            .unwrap()
            .contains("Durability not confirmed"),
        "{overview}"
    );
    std::fs::remove_file(&armed).unwrap();
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    h = start_with(&state, "demo", &env);
    let c = login(&h);
    assert_eq!(
        get(&h, &c, "/api/overview")["workstreams"][0]["priority"],
        "now",
        "the landed change survives a restart"
    );
    let (status, _) = post(
        &h,
        &c,
        &format!("/api/workstreams/{w}/priority"),
        r#"{"priority":"next"}"#,
    );
    assert_eq!(status, 200);
    let overview = get(&h, &c, "/api/overview");
    assert_eq!(overview["workstreams"][0]["priority"], "next");
    assert!(
        !overview["ledger_error"]
            .as_str()
            .unwrap_or("")
            .contains("Durability not confirmed"),
        "{overview}"
    );
}

#[test]
fn run_summary_pages_exclude_launch_payloads_and_details_are_on_demand() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("Summaries").unwrap();
    let w = store
        .create_workstream(&p.id, "All history retained")
        .unwrap();
    let text = "PRIVATE_LAUNCH_CONTENT".repeat(1000);
    let settings = drover::workflow::EffectiveLaunch {
        agent_kind: drover::state::AgentKind::None,
        workstream_id: w.id.clone(),
        workflow_id: "wf".into(),
        workflow_revision: 1,
        workflow_name: "Frozen".into(),
        host: "local".into(),
        cwd: "/tmp".into(),
        cli: "claude".into(),
        model: None,
        instructions: text.clone(),
        prompt: text.clone(),
        final_prompt: text.clone(),
    };
    let run = store
        .create_run_with_launch(&w.id, "claude", "/tmp", "demo", Some(settings.clone()))
        .unwrap();
    store
        .update_run(&run.id, |r| {
            r.status = drover::state::RunStatus::Failed;
            r.completed_ms = Some(41);
            r.archived_ms = Some(42);
            r.source_preview = Some(drover::planning::SourcePreview {
                request: drover::planning::SourceRequest::Document {
                    attachment_id: "attachment".into(),
                },
                options: Default::default(),
                source: drover::planning::RunSource::Document {
                    artifact_id: "artifact".into(),
                    attachment_id: "attachment".into(),
                    attachment_revision: 1,
                    reference: drover::planning::DocumentReference::File {
                        host: "local".into(),
                        path: "/tmp/doc.md".into(),
                    },
                },
                settings,
                execution_spoke_id: None,
                execution_session: Some("demo".into()),
            });
        })
        .unwrap();
    drop(store);
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let host = format!("127.0.0.1:{}", h.port);
    let (status, _, body) = req(
        h.port,
        "GET",
        "/api/run-summaries/v1?limit=1",
        &host,
        Some(&cookie),
        None,
    );
    assert_eq!(status, 200, "versioned compact summaries must be available");
    assert!(
        body.len() < 6000,
        "one compact row grew with launch instructions: {} bytes",
        body.len()
    );
    assert!(!body.contains("PRIVATE_LAUNCH_CONTENT"));
    let page = json(&body);
    assert_eq!(page["version"], 1);
    assert_eq!(page["total"], 1);
    assert_eq!(page["runs"][0]["id"], run.id);
    assert_eq!(page["runs"][0]["completed_ms"], 41);
    assert_eq!(page["runs"][0]["archived_ms"], 42);
    assert_eq!(page["runs"][0]["herdr_target"]["session"], "demo");
    assert!(page["runs"][0].get("launch").is_none());
    assert!(page["runs"][0].get("source_preview").is_none());
    assert!(page["runs"][0].get("verification").is_some());
    assert_eq!(
        page["runs"][0]["source"],
        serde_json::json!({"kind":"document","artifact_id":"artifact","attachment_id":"attachment"}),
        "summaries need navigation IDs, not full source paths or credentials"
    );
    let detail = get(&h, &cookie, &format!("/api/runs/{}/detail/v1", run.id));
    assert_eq!(detail["run"]["id"], run.id);
    assert_eq!(detail["run"]["launch"]["final_prompt"], text);
    assert_eq!(
        detail["run"]["source_preview"]["settings"]["final_prompt"],
        text
    );
}

#[test]
fn run_observations_belong_to_native_detail_snapshots_not_cursor_request_clocks() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes.json");
    std::fs::write(&panes, snapshot("term_a", "sess-1", "claude")).unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("Observation snapshots").unwrap();
    let workstream = store
        .create_workstream(&project.id, "Cursor observations")
        .unwrap();
    let unknown = store
        .create_run(&workstream.id, "claude", "/tmp", "demo")
        .unwrap();
    store
        .update_run(&unknown.id, |run| run.created_ms = 30)
        .unwrap();
    let active = store
        .create_run(&workstream.id, "claude", "/tmp", "demo")
        .unwrap();
    store
        .update_run(&active.id, |run| {
            run.created_ms = 20;
            run.status = drover::state::RunStatus::Running;
            run.pane_id = Some("w1:p1".into());
            run.terminal_id = Some("term_a".into());
            run.agent_session = Some("sess-1".into());
            run.herdr_target = Some(drover::herdr::HerdrTarget::tui("demo"));
        })
        .unwrap();
    let older = store
        .create_run(&workstream.id, "claude", "/tmp", "demo")
        .unwrap();
    store
        .update_run(&older.id, |run| run.created_ms = 10)
        .unwrap();
    drop(store);
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
    );
    let cookie = login(&h);
    let first = get(&h, &cookie, "/api/run-summaries/v1?limit=1");
    let cursor = first["next_cursor"].as_str().unwrap();
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("cursor", cursor)
        .append_pair("limit", "1")
        .finish();
    let path = format!("/api/run-summaries/v1?{query}");
    let page = get(&h, &cookie, &path);
    assert_eq!(page["runs"][0]["id"], active.id);
    std::thread::sleep(Duration::from_millis(10));
    assert_eq!(
        page["runs"],
        get(&h, &cookie, &path)["runs"],
        "a live pane must not inject a request clock into fixed-cursor records"
    );
    assert!(
        page["runs"][0].get("observation_ms").is_none(),
        "volatile native detail observations do not belong in compact cursor records"
    );
    let unknown = run_view(&h, &cookie, &unknown.id);
    assert_eq!(unknown["status"], "unknown");
    assert!(
        unknown["observation_ms"].is_null(),
        "a successful host read cannot invent an observation of an unknown no-pane run"
    );
    let first = run_view(&h, &cookie, &active.id);
    assert_eq!(first["verification"]["state"], "verified");
    let first_time = first["observation_ms"]
        .as_u64()
        .expect("verified native detail has an observation time");
    std::thread::sleep(Duration::from_millis(10));
    let second = run_view(&h, &cookie, &active.id);
    assert!(
        second["observation_ms"].as_u64().unwrap() > first_time,
        "a genuinely new native detail snapshot must advance its observation time"
    );
    std::fs::write(
        &panes,
        snapshot("replacement_terminal", "replacement_session", "claude"),
    )
    .unwrap();
    let reused = run_view(&h, &cookie, &active.id);
    assert_ne!(reused["verification"]["state"], "verified");
    assert!(
        reused["observation_ms"].is_null(),
        "a replacement occupant is not a new verified observation of this run"
    );
}

#[test]
fn run_summary_cursor_keeps_membership_and_order_while_runs_are_added_and_renamed() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("Pages").unwrap();
    let w = store.create_workstream(&p.id, "Complete history").unwrap();
    let mut expected = Vec::new();
    for time in [10, 10, 11, 12, 13] {
        let r = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        store.update_run(&r.id, |r| r.created_ms = time).unwrap();
        expected.push((time, r.id));
    }
    expected.sort_by(|a, b| b.cmp(a));
    let expected: Vec<_> = expected.into_iter().map(|(_, id)| id).collect();
    drop(store);
    let mut h = start(dir.path(), "demo");
    let cookie = login(&h);
    let first = get(&h, &cookie, "/api/run-summaries/v1?limit=2");
    assert_eq!(first["total"], 5);
    let cursor = first["next_cursor"]
        .as_str()
        .expect("a bounded first page must expose continuation");
    let new = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{}/runs", w.id),
        &serde_json::json!({"cwd":"/tmp","cli":"claude"}).to_string(),
    )
    .1;
    assert_eq!(new["ok"], true);
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/runs/{}/name", expected[3]),
            r#"{"agent_kind":"review","custom_name":"Changed between pages"}"#
        )
        .0,
        200
    );
    let mut reporter = McpClient::from_command(
        env!("CARGO_BIN_EXE_drover"),
        &[
            "mcp".into(),
            "--socket".into(),
            hub_socket(dir.path()).to_string_lossy().into_owned(),
            "--run".into(),
            expected[3].clone(),
        ],
    );
    assert!(
        !reporter
            .tool(
                "drover_report_status",
                serde_json::json!({"message":"Working between pages"})
            )
            .0
    );
    drop(reporter);
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    drop(h);
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let mut actual: Vec<String> = first["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().into())
        .collect();
    let mut next = Some(cursor.to_owned());
    while let Some(cursor) = next {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("cursor", &cursor)
            .append_pair("limit", "2")
            .finish();
        let page = get(&h, &cookie, &format!("/api/run-summaries/v1?{query}"));
        assert_eq!(page["total"], 5);
        assert_eq!(
            page["runs"],
            get(&h, &cookie, &format!("/api/run-summaries/v1?{query}"))["runs"],
            "cursor retry duplicated or skipped records"
        );
        actual.extend(
            page["runs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_str().unwrap().to_owned()),
        );
        next = page["next_cursor"].as_str().map(str::to_owned);
    }
    assert_eq!(actual, expected);
    assert_eq!(
        get(
            &h,
            &cookie,
            &format!("/api/runs/{}/summary/v1", expected[3])
        )["run"]["reported_status"],
        "Working between pages"
    );
    let host = format!("127.0.0.1:{}", h.port);
    for path in [
        "/api/run-summaries/v1?limit=0",
        "/api/run-summaries/v1?limit=201",
        "/api/run-summaries/v1?cursor=invalid",
    ] {
        assert_eq!(req(h.port, "GET", path, &host, Some(&cookie), None).0, 400);
    }
    let changed = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("cursor", cursor)
        .append_pair("host", "another-host")
        .finish();
    assert_eq!(
        req(
            h.port,
            "GET",
            &format!("/api/run-summaries/v1?{changed}"),
            &host,
            Some(&cookie),
            None
        )
        .0,
        400,
        "a cursor cannot silently change filters"
    );
    assert_eq!(
        req(h.port, "GET", "/api/runs", &host, Some(&cookie), None).0,
        404,
        "retired full list must not silently change shape"
    );

    assert_eq!(
        get(&h, &cookie, "/api/run-summaries/v1?limit=2")["total"],
        6
    );
}

#[test]
fn run_summary_attention_includes_old_uncertain_runs_outside_the_recent_page() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("Queue").unwrap();
    let w = store.create_workstream(&p.id, "Old attention").unwrap();
    let old = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    store
        .update_run(&old.id, |r| {
            r.status = drover::state::RunStatus::Unknown;
            r.launch_prompt_outcome = Some(drover::state::InputOutcome::DeliveryUnknown);
        })
        .unwrap();
    for _ in 0..55 {
        store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    }
    drop(store);
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let recent = get(&h, &cookie, "/api/run-summaries/v1?limit=2");
    assert!(recent["runs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["id"] != old.id));
    let attention = get(&h, &cookie, "/api/run-summaries/v1?attention=true&limit=2");
    assert_eq!(attention["runs"].as_array().unwrap().len(), 1);
    assert_eq!(attention["runs"][0]["id"], old.id);
    assert_eq!(
        attention["runs"][0]["launch_prompt_outcome"],
        "delivery_unknown"
    );
}

#[test]
fn run_summary_workstream_page_can_open_old_history_without_paging_other_workstreams() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("Scopes").unwrap();
    let old_ws = store.create_workstream(&p.id, "Old").unwrap();
    let recent_ws = store.create_workstream(&p.id, "Recent").unwrap();
    let old = store
        .create_run(&old_ws.id, "claude", "/tmp", "demo")
        .unwrap();
    for _ in 0..55 {
        store
            .create_run(&recent_ws.id, "claude", "/tmp", "demo")
            .unwrap();
    }
    drop(store);
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let page = get(
        &h,
        &cookie,
        &format!("/api/run-summaries/v1?workstream_id={}&limit=2", old_ws.id),
    );
    assert_eq!(page["total"], 1);
    assert_eq!(page["runs"][0]["id"], old.id);
    assert!(page["next_cursor"].is_null());
}

#[test]
fn run_summary_search_finds_readable_names_beyond_the_recent_page() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("Search").unwrap();
    let w = store.create_workstream(&p.id, "History").unwrap();
    let old = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    store
        .name_run(&old.id, drover::state::AgentKind::Review, Some("Old audit"))
        .unwrap();
    for _ in 0..55 {
        store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    }
    drop(store);
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let page = get(
        &h,
        &cookie,
        "/api/run-summaries/v1?search=old%20AUDIT&limit=2",
    );
    assert_eq!(page["total"], 1);
    assert_eq!(page["runs"][0]["id"], old.id);
}

#[test]
fn search_cursor_rejects_a_rename_that_changes_membership() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("Project").unwrap();
    let ws = store.create_workstream(&project.id, "Runs").unwrap();
    let mut ids = Vec::new();
    for created_ms in [1, 2] {
        let run = store.create_run(&ws.id, "claude", "/tmp", "demo").unwrap();
        store
            .update_run(&run.id, |run| run.created_ms = created_ms)
            .unwrap();
        store
            .name_run(
                &run.id,
                drover::state::AgentKind::None,
                Some("Matching name"),
            )
            .unwrap();
        ids.push(run.id);
    }
    drop(store);
    let hub = start(dir.path(), "demo");
    let cookie = login(&hub);
    let route = "/api/run-summaries/v1?search=Matching&limit=1";
    let first = get(&hub, &cookie, route);
    assert_eq!(first["runs"][0]["id"], ids[1]);
    let cursor = first["next_cursor"].as_str().unwrap();
    let (status, body) = post(
        &hub,
        &cookie,
        &format!("/api/runs/{}/name", ids[0]),
        r#"{"agent_kind":"none","custom_name":"Renamed"}"#,
    );
    assert_eq!(status, 200, "{body}");
    let encoded = url::form_urlencoded::byte_serialize(cursor.as_bytes()).collect::<String>();
    let (status, _, body) = req(
        hub.port,
        "GET",
        &format!("{route}&cursor={encoded}"),
        "localhost",
        Some(&cookie),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("cursor"), "{body}");
}

#[test]
fn run_summary_attention_keeps_old_local_outage_runs_and_excludes_other_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("Outage").unwrap();
    let w = store
        .create_workstream(&p.id, "Retained affected runs")
        .unwrap();
    let old = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    store
        .update_run(&old.id, |r| {
            r.created_ms = 1;
            r.status = drover::state::RunStatus::Running;
        })
        .unwrap();
    for archived in [false, true] {
        let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = drover::state::RunStatus::Running;
                r.archived_ms = archived.then_some(3);
                r.completed_ms = (!archived).then_some(3);
            })
            .unwrap();
    }
    let foreign = store
        .create_run(&w.id, "claude", "/tmp", "other-session")
        .unwrap();
    store
        .update_run(&foreign.id, |r| {
            r.created_ms = 2;
            r.status = drover::state::RunStatus::Running;
        })
        .unwrap();
    for i in 0..55 {
        let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        store
            .update_run(&run.id, |r| {
                r.created_ms = 10 + i;
                r.status = drover::state::RunStatus::Failed;
            })
            .unwrap();
    }
    drop(store);
    let outage = dir.path().join("outage");
    std::fs::write(&outage, "offline").unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_OUTAGE", outage.to_str().unwrap())],
    );
    let cookie = login(&h);
    let panes = get(&h, &cookie, "/api/panes");
    assert_eq!(panes["affected_run_ids"], serde_json::json!([old.id]));
    let hosts = get(&h, &cookie, "/api/hosts");
    assert_eq!(hosts["hosts"][0]["affected_runs"], 1, "{hosts}");
    let recent = get(&h, &cookie, "/api/run-summaries/v1?limit=2");
    assert!(recent["runs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["id"] != old.id));
    let attention = get(&h, &cookie, "/api/run-summaries/v1?attention=true&limit=2");
    assert_eq!(attention["runs"].as_array().unwrap().len(), 1);
    assert_eq!(attention["runs"][0]["id"], old.id);
}

#[test]
fn the_ui_post_archives_a_stale_run_unverified_without_touching_markdown() {
    // Synthetic: a run recorded on `drover-demo`, a hub on `demo`. The POST body is
    // exactly what the UI sends; map Markdown stays byte-identical.
    let dir = tempfile::tempdir().unwrap();
    let markdown = dir.path().join("map.md");
    std::fs::write(&markdown, "# Map\nStatus: claimed\n").unwrap();
    let before = std::fs::read(&markdown).unwrap();
    let run = |id: &str| {
        serde_json::json!({"id":id,"workstream_id":"w","cli":"claude","cwd":"/tmp","status":"running",
        "detail":"Fixture","herdr_session":"drover-demo","herdr_target":{"backend":"tui","session":"drover-demo"},
        "pane_id":"w1:p1","terminal_id":"t-demo","created_ms":1})
    };
    std::fs::write(
        state_file(dir.path()),
        serde_json::json!({"projects":[{"id":"p","name":"P"}],"workstreams":[{"id":"w","project_id":"p","name":"W"}],
        "runs":[run("stale"),run("stale2")]})
        .to_string(),
    )
    .unwrap();
    // The recorded session answers like a stopped Herdr server; others use the fixture.
    let stub = dir.path().join("herdr-stub");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\nif [ \"$2\" = drover-demo ]; then echo '{{\"error\":{{\"code\":\"server_not_running\",\"message\":\"no herdr server is running\"}}}}' >&2; exit 1; fi\nexec '{FAKE_HERDR}' \"$@\"\n"
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let h = start_bin(dir.path(), "demo", stub.to_str().unwrap(), &[]);
    let cookie = login(&h);
    // Archive lists the warnings and changes nothing until the same action repeats with their keys.
    let (status, listed) = post(&h, &cookie, "/api/runs/stale/archive", r#"{}"#);
    assert_eq!(status, 400, "no confirmation, no archive: {listed}");
    let codes: Vec<&str> = listed["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"target_changed"), "{listed}");
    let keys: Vec<_> = listed["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["key"].clone())
        .collect();
    // One warning left out is still not confirmed.
    let (status, body) = post(
        &h,
        &cookie,
        "/api/runs/stale/archive",
        &serde_json::json!({ "acknowledged": &keys[..1] }).to_string(),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body["warnings"].is_array(), "{body}");
    let (status, body) = post(
        &h,
        &cookie,
        "/api/runs/stale/archive",
        &serde_json::json!({ "acknowledged": keys }).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert!(body["run"]["archived_ms"].is_number(), "{body}");
    // The scope form lists the remaining run and archives atomically on confirmation.
    let (status, listed) = post(
        &h,
        &cookie,
        "/api/scopes/lifecycle",
        r#"{"scope":{"kind":"workstream","id":"w"},"archived":true}"#,
    );
    assert_eq!(status, 400, "{listed}");
    let keys: Vec<_> = listed["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["key"].clone())
        .collect();
    assert!(!keys.is_empty(), "{listed}");
    let (status, body) = post(
        &h,
        &cookie,
        "/api/scopes/lifecycle",
        &serde_json::json!({"scope":{"kind":"workstream","id":"w"},"archived":true,"acknowledged":keys}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let state = json(&std::fs::read_to_string(state_file(dir.path())).unwrap());
    assert!(state["unverified_archives"]["stale"].is_object(), "{state}");
    assert!(
        state["unverified_archives"]["stale2"].is_object(),
        "{state}"
    );
    assert_eq!(std::fs::read(&markdown).unwrap(), before);
}

/// A real run through the harness: the outcomes endpoint reads the ledger the hub
/// wrote, needs the owner login, rejects a bad `since`, and never carries the
/// question or answer text.
#[test]
fn outcomes_summarise_a_real_runs_ledger_behind_the_owner_login() {
    const QUESTION: &str = "PRIVATE-QUESTION-outcome-3321";
    const ANSWER: &str = "PRIVATE-ANSWER-outcome-8842";
    let dir = tempfile::tempdir().unwrap();
    let h = start_with(dir.path(), "demo", &[]);
    let cookie = login(&h);
    let host = format!("127.0.0.1:{}", h.port);
    // Read-only and behind the same login as the other read routes.
    let (status, _, _) = req(h.port, "GET", "/api/outcomes", &host, None, None);
    assert_eq!(status, 401, "an unauthenticated request is refused");
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run_id = v["run"]["id"].as_str().unwrap().to_string();
    let cfg = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("state/mcp")
        .join(format!("{run_id}.json"));
    let mut mcp = McpClient::from_config(cfg.to_str().unwrap());
    mcp.send(
        "initialize",
        serde_json::json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}),
    );
    mcp.recv();
    writeln!(
        mcp.child.stdin.as_mut().unwrap(),
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .unwrap();
    let id = mcp.tool_send(
        "drover_ask_question",
        serde_json::json!({"question":QUESTION}),
    );
    let q = wait_for_question(&h, &cookie);
    let qid = q["id"].as_str().unwrap().to_string();
    let (status, _) = post(
        &h,
        &cookie,
        &format!("/api/questions/{qid}/answer"),
        &serde_json::json!({"answer":ANSWER}).to_string(),
    );
    assert_eq!(status, 200);
    assert_eq!(mcp.recv()["id"], id);
    let (error, _) = mcp.tool(
        "drover_report_artifact",
        serde_json::json!({"report_id":"out-1","reference":{"kind":"url","url":"https://example.com/doc"},"title":"Doc"}),
    );
    assert!(!error);
    // Ledger flushes are asynchronous with the call: wait for the events.
    let until = std::time::Instant::now() + Duration::from_secs(10);
    let body = loop {
        let body = get(&h, &cookie, "/api/outcomes?since=0");
        let run = &body["outcomes"]["workstreams"][0]["runs"][0];
        if run["owner_needed"] == 1 && run["artifacts"].as_array().is_some_and(|a| !a.is_empty()) {
            break body;
        }
        assert!(
            std::time::Instant::now() < until,
            "events never reached outcomes: {body}"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    eprintln!("OUTCOMES {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["outcomes"]["status"], "ready");
    let run = &body["outcomes"]["workstreams"][0]["runs"][0];
    assert_eq!(run["run_id"], run_id.as_str());
    assert_eq!(run["link"], format!("#run:{run_id}"));
    assert_eq!(run["artifacts"][0]["reference"], "https://example.com/doc");
    assert_eq!(run["finished"], "unknown", "no exit is recorded yet");
    assert_eq!(run["duration_ms"], "unknown");
    assert!(run["launched_ms"].is_u64());
    let text = body.to_string();
    for private in [QUESTION, ANSWER, "outcome-3321", "outcome-8842"] {
        assert!(
            !text.contains(private),
            "{private} reached outcomes: {text}"
        );
    }
    // A window after everything that happened lists nothing.
    let later = get(&h, &cookie, "/api/outcomes?since=99999999999999");
    assert_eq!(
        later["outcomes"]["workstreams"].as_array().unwrap().len(),
        0
    );
    assert_eq!(later["outcomes"]["status"], "ready");
    assert_eq!(later["outcomes"]["since_ms"], later["outcomes"]["until_ms"]);
    assert_eq!(body["outcomes"]["truncated"], false);
    // A repeated `since` is the same JSON 400, not a framework rejection.
    let (status, _, b) = req(
        h.port,
        "GET",
        "/api/outcomes?since=1&since=2",
        &host,
        Some(&cookie),
        None,
    );
    assert_eq!(status, 400);
    assert_eq!(
        json(&b)["error"],
        "since must be a Unix timestamp in milliseconds"
    );
    // A bad `since` is a 400 with a fixed message.
    for bad in ["abc", "-5", "1.5", "7d", ""] {
        let (status, _, b) = req(
            h.port,
            "GET",
            &format!("/api/outcomes?since={bad}"),
            &host,
            Some(&cookie),
            None,
        );
        assert_eq!(status, 400, "since={bad:?}");
        assert_eq!(
            json(&b)["error"],
            "since must be a Unix timestamp in milliseconds"
        );
    }
}
