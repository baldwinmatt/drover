use super::write_pane_snapshot;
use crate::common::*;
use std::time::{Duration, Instant};

#[test]
fn overview_lists_projects_by_priority_then_stored_position() {
    let dir = tempfile::tempdir().unwrap();
    // Older state has no rank data and keeps its file order within a bucket.
    std::fs::write(
        state_file(dir.path()),
        r#"{"projects":[{"id":"p_a","name":"A"},{"id":"p_b","name":"B"},{"id":"p_c","name":"C"}],"workstreams":[]}"#,
    )
    .unwrap();
    let mut h = start(dir.path(), "demo");
    let cookie = login(&h);
    let host = format!("127.0.0.1:{}", h.port);
    let names = |h: &Hub| -> Vec<String> {
        let o = json(&req(h.port, "GET", "/api/overview", &host, Some(&cookie), None).2);
        o["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(names(&h), ["A", "B", "C"]);
    let (status, _) = post(
        &h,
        &cookie,
        "/api/projects/p_a/priority",
        r#"{"priority":"later"}"#,
    );
    assert_eq!(status, 200);
    let (status, _) = post(
        &h,
        &cookie,
        "/api/projects/p_c/priority",
        r#"{"priority":"now"}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(names(&h), ["C", "B", "A"]);
    h.child.kill().unwrap();
    h.child.wait().unwrap();
}

#[test]
fn move_endpoints_reorder_within_a_bucket_validate_and_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        state_file(dir.path()),
        r#"{"projects":[{"id":"p_a","name":"A"},{"id":"p_b","name":"B"}],"workstreams":[{"id":"w_1","project_id":"p_a","name":"w1"},{"id":"w_2","project_id":"p_a","name":"w2"}]}"#,
    )
    .unwrap();
    let mut h = start(dir.path(), "demo");
    let cookie = login(&h);
    let host = format!("127.0.0.1:{}", h.port);
    let order = |h: &Hub, cookie: &str, list: &str| -> Vec<String> {
        let o = json(&req(h.port, "GET", "/api/overview", &host, Some(cookie), None).2);
        o[list]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_str().unwrap().to_string())
            .collect()
    };
    let (status, _, body) = req(
        h.port,
        "POST",
        "/api/projects/p_b/move",
        &host,
        Some(&cookie),
        Some(r#"{"direction":"up"}"#),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(json(&body)["project"]["id"], "p_b");
    let (status, value) = post(
        &h,
        &cookie,
        "/api/workstreams/w_2/move",
        r#"{"direction":"up"}"#,
    );
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["workstream"]["id"], "w_2");
    assert_eq!(order(&h, &cookie, "projects"), ["p_b", "p_a"]);
    assert_eq!(order(&h, &cookie, "workstreams"), ["w_2", "w_1"]);
    // The edge is a successful no-op.
    let (status, _) = post(
        &h,
        &cookie,
        "/api/projects/p_b/move",
        r#"{"direction":"up"}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(order(&h, &cookie, "projects"), ["p_b", "p_a"]);
    // Owner authentication, unknown ids and bad directions.
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/projects/p_a/move",
            &host,
            None,
            Some(r#"{"direction":"up"}"#)
        )
        .0,
        401
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/projects/missing/move",
            r#"{"direction":"up"}"#
        )
        .0,
        400
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/workstreams/missing/move",
            r#"{"direction":"down"}"#
        )
        .0,
        400
    );
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/projects/p_a/move",
            &host,
            Some(&cookie),
            Some(r#"{"direction":"left"}"#)
        )
        .0,
        422
    );
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    assert_eq!(order(&h, &cookie, "projects"), ["p_b", "p_a"]);
    assert_eq!(order(&h, &cookie, "workstreams"), ["w_2", "w_1"]);
}

#[test]
fn priorities_default_validate_and_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    // State written before priority existed must still load.
    std::fs::write(state_file(dir.path()), r#"{"projects":[{"id":"p_old","name":"Old"}],"workstreams":[{"id":"w_old","project_id":"p_old","name":"Old work"}]}"#).unwrap();
    let mut h = start(dir.path(), "demo");
    let cookie = login(&h);
    let host = format!("127.0.0.1:{}", h.port);
    let overview = json(&req(h.port, "GET", "/api/overview", &host, Some(&cookie), None).2);
    assert_eq!(overview["projects"][0]["priority"], "next");
    assert_eq!(overview["workstreams"][0]["priority"], "next");
    let (_, project) = post(&h, &cookie, "/api/projects", r#"{"name":"New"}"#);
    assert_eq!(project["project"]["priority"], "next");
    let (_, workstream) = post(
        &h,
        &cookie,
        "/api/projects/p_old/workstreams",
        r#"{"name":"New work"}"#,
    );
    assert_eq!(workstream["workstream"]["priority"], "next");
    for priority in ["now", "later", "next", "parked"] {
        let body = format!(r#"{{"priority":"{priority}"}}"#);
        for (path, field) in [
            ("/api/projects/p_old/priority", "project"),
            ("/api/workstreams/w_old/priority", "workstream"),
        ] {
            let (status, value) = post(&h, &cookie, path, &body);
            assert_eq!(status, 200, "{value}");
            assert_eq!(value[field]["priority"], priority);
        }
    }
    // Setters require owner authentication; unknown IDs and values do not mutate state.
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/projects/p_old/priority",
            &host,
            None,
            Some(r#"{"priority":"now"}"#)
        )
        .0,
        401
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/projects/missing/priority",
            r#"{"priority":"now"}"#
        )
        .0,
        400
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/workstreams/missing/priority",
            r#"{"priority":"now"}"#
        )
        .0,
        400
    );
    // Invalid enum payload has a plain text framework response.
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/projects/p_old/priority",
            &host,
            Some(&cookie),
            Some(r#"{"priority":"urgent"}"#)
        )
        .0,
        422
    );
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let host = format!("127.0.0.1:{}", h.port);
    let overview = json(&req(h.port, "GET", "/api/overview", &host, Some(&cookie), None).2);
    // Lists are ranked: the new next-priority items now precede the parked ones.
    let find = |list: &str, id: &str| {
        overview[list]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(find("projects", "p_old")["priority"], "parked");
    assert_eq!(find("workstreams", "w_old")["priority"], "parked");
    assert_eq!(overview["projects"][1]["id"], "p_old");
}

#[test]
fn workflow_preview_rechecks_revision_and_freezes_effective_settings() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"session-workflow","agent_status":"idle"}]}).to_string()).unwrap();
    let mut h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (_, p) = post(&h, &cookie, "/api/projects", r#"{"name":"Workflows"}"#);
    let pid = p["project"]["id"].as_str().unwrap();
    let (_, w) = post(
        &h,
        &cookie,
        &format!("/api/projects/{pid}/workstreams"),
        r#"{"name":"Feature"}"#,
    );
    let ws = w["workstream"]["id"].as_str().unwrap();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/projects/{pid}/execution"),
            &serde_json::json!({"default_host":"local","checkouts":{"local":dir.path()}})
                .to_string()
        )
        .0,
        200
    );
    let fields = serde_json::json!({"name":"Review","instructions":"Read the parser","cli":"claude","model":"sonnet"});
    let (_, f) = post(
        &h,
        &cookie,
        &format!("/api/projects/{pid}/workflows"),
        &fields.to_string(),
    );
    let fid = f["workflow"]["id"].as_str().unwrap();
    let options = serde_json::json!({"workflow_id":fid,"prompt":"Find the edge case"});
    let preview_path = format!("/api/workstreams/{ws}/preview");
    let launch_path = format!("/api/workstreams/{ws}/workflow-runs");
    let (st, p1) = post(&h, &cookie, &preview_path, &options.to_string());
    assert_eq!(st, 200, "{p1}");
    let (_, first) = post(
        &h,
        &cookie,
        &launch_path,
        &serde_json::json!({"request_id":"confirm-first","options":options,"expected":p1["preview"]}).to_string(),
    );
    assert_eq!(first["run"]["launch"]["workflow_revision"], 1);
    let deadline = Instant::now() + Duration::from_secs(10);
    while run_view(&h, &cookie, first["run"]["id"].as_str().unwrap())["launch_prompt_outcome"]
        != "submitted"
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    let edited = serde_json::json!({"workflow_id":fid,"name":"Review","instructions":"Read the tests","cli":"codex","model":"gpt-5.4"});
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/projects/{pid}/workflows"),
            &edited.to_string()
        )
        .0,
        200
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            &launch_path,
            &serde_json::json!({"request_id":"confirm-stale","options":options,"expected":p1["preview"]}).to_string()
        )
        .0,
        400,
        "stale preview launched"
    );
    // The next launched CLI occupies the synthetic new tab.
    write_pane_snapshot(&panes, serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"codex","agent_session":"session-workflow2","agent_status":"idle"}]}).to_string()).unwrap();
    let (_, p2) = post(&h, &cookie, &preview_path, &options.to_string());
    assert_eq!(p2["preview"]["workflow_revision"], 2);
    assert_eq!(p2["preview"]["cli"], "codex");
    let (st, second) = post(
        &h,
        &cookie,
        &launch_path,
        &serde_json::json!({"request_id":"confirm-second","options":options,"expected":p2["preview"]}).to_string(),
    );
    assert_eq!(st, 200, "{second}");
    let (_, repeated) = post(&h,&cookie,&launch_path,&serde_json::json!({"request_id":"confirm-first","options":options,"expected":p1["preview"]}).to_string());
    assert_eq!(repeated["run"]["id"], first["run"]["id"]);
    assert_eq!(post(&h,&cookie,&launch_path,&serde_json::json!({"request_id":"confirm-first","options":options,"expected":p2["preview"]}).to_string()).0,400);
    let (_, other) = post(
        &h,
        &cookie,
        &format!("/api/projects/{pid}/workstreams"),
        r#"{"name":"Other"}"#,
    );
    let other_id = other["workstream"]["id"].as_str().unwrap();
    assert_eq!(post(&h,&cookie,&format!("/api/workstreams/{other_id}/workflow-runs"),&serde_json::json!({"request_id":"tampered-workstream","options":options,"expected":p2["preview"]}).to_string()).0,400);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(&log)
        .unwrap_or_default()
        .contains("Read the tests")
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("--model sonnet"));
    assert!(calls.contains("--model gpt-5.4"));
    assert!(calls.contains("agent prompt w1:p9 Read the tests\n\nFind the edge case"));
    assert_eq!(
        post(
            &h,
            &cookie,
            &preview_path,
            &serde_json::json!({"workflow_id":fid,"prompt":"Task","host":"offline"}).to_string()
        )
        .0,
        400
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            &preview_path,
            &serde_json::json!({"workflow_id":fid,"prompt":"Task","cli":"claude"}).to_string()
        )
        .0,
        400
    );
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    drop(h);
    h = start(dir.path(), "demo");
    let cookie = login(&h);
    let (_,repeated_after_restart)=post(&h,&cookie,&launch_path,&serde_json::json!({"request_id":"confirm-first","options":options,"expected":p1["preview"]}).to_string());
    assert_eq!(repeated_after_restart["run"]["id"], first["run"]["id"]);
    let id = first["run"]["id"].as_str().unwrap();
    let first_after = run_view(&h, &cookie, id);
    assert_eq!(first_after["launch"]["workflow_revision"], 1);
    assert_eq!(
        first_after["launch"]["final_prompt"],
        "Read the parser\n\nFind the edge case"
    );
    assert_eq!(first_after["launch"]["cli"], "claude");
    assert_eq!(
        run_view(&h, &cookie, second["run"]["id"].as_str().unwrap())["launch"]["workflow_revision"],
        2
    );
}

#[test]
fn stalled_workflow_checkout_does_not_block_live_owner_requests() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let checkout = root.join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    let state = dir.path().join("hub");
    std::fs::create_dir(&state).unwrap();
    let mut store = open_store(&state);
    let p = store.create_project("P").unwrap();
    let w = store.create_workstream(&p.id, "W").unwrap();
    store
        .configure_project(
            &p.id,
            Some("local".into()),
            [("local".into(), checkout.to_str().unwrap().into())].into(),
        )
        .unwrap();
    let workflow = store
        .save_workflow(
            &p.id,
            None,
            drover::workflow::WorkflowFields {
                name: "Task".into(),
                instructions: "Do the task".into(),
                ..Default::default()
            },
        )
        .unwrap();
    drop(store);
    let shim = filesystem_fault_shim(dir.path());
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
            ("TEST_FS_STALL_PATH", checkout.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    std::thread::scope(|scope| {
        let preview = scope.spawn(|| {
            post(
                &h,
                &cookie,
                &format!("/api/workstreams/{}/preview", w.id),
                &serde_json::json!({"workflow_id":workflow.id,"prompt":"Task"}).to_string(),
            )
        });
        wait_until("checkout stall to begin", || {
            root.join("checkout.entered").exists()
        });
        let started = Instant::now();
        get(&h, &cookie, "/api/overview");
        let elapsed = started.elapsed();
        std::fs::write(root.join("checkout.release"), "release").unwrap();
        let (status, reply) = preview.join().unwrap();
        assert_eq!(status, 200, "{reply}");
        assert!(
            elapsed < Duration::from_millis(500),
            "checkout stat blocked live requests for {elapsed:?}"
        );
    });
}
