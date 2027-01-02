use crate::common::*;
use std::io::Write;
use std::time::Duration;

#[test]
fn a_partial_mcp_line_has_a_deadline_instead_of_hanging_the_suite() {
    let (reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
    writer.write_all(b"{\"result\":").unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let result = read_line_with_timeout(
            &mut std::io::BufReader::new(reader),
            Duration::from_millis(50),
        );
        tx.send(result).unwrap();
    });
    let result = rx.recv_timeout(Duration::from_millis(300));
    drop(writer);
    worker.join().unwrap();
    let error = result
        .expect("a partial MCP response ignored its deadline")
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
}

#[test]
fn a_partially_written_mcp_config_is_not_ready() {
    // Captured flake: remote_map_operations_claim_only_the_authoritative_spoke_checkout
    // panicked in McpClient::from_config with "EOF while parsing a value" because
    // the test started the client as soon as the file existed, before it was written.
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("run.json");
    assert!(!mcp_config_ready(&config));
    std::fs::write(&config, "").unwrap();
    assert!(!mcp_config_ready(&config), "an empty config is not ready");
    std::fs::write(&config, "{\"mcpServers\": {").unwrap();
    assert!(!mcp_config_ready(&config), "a partial config is not ready");
    std::fs::write(&config, "{\"mcpServers\":{}}").unwrap();
    assert!(mcp_config_ready(&config));
}

#[test]
fn late_mcp_cancel_preserves_answer_acknowledgment() {
    use std::os::unix::net::UnixListener;
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = hub_socket(dir.path());
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let accept = || {
        let mut peer = None;
        wait_until("MCP daemon connection", || match listener.accept() {
            Ok((stream, _)) => {
                peer = Some(stream);
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => false,
            Err(error) => panic!("accept failed: {error}"),
        });
        std::io::BufReader::new(peer.unwrap())
    };
    let mut bridge = McpClient::from_command(
        env!("CARGO_BIN_EXE_drover"),
        &[
            "mcp".into(),
            "--socket".into(),
            socket.to_str().unwrap().into(),
            "--run".into(),
            "test".into(),
        ],
    );
    let id = bridge.tool_send("drover_get_answer", serde_json::json!({"question_id":"q"}));
    let mut wait = accept();
    let request = json(&read_line_with_timeout(&mut wait, Duration::from_secs(2)).unwrap());
    assert_eq!(request["op"], "wait_answer");
    writeln!(wait.get_mut(), "{}", serde_json::json!({
        "ok":true,
        "question":{"id":"q","run_id":"test","text":"Ready?","status":"answer_saved","answer":"Yes","asked_ms":1},
    })).unwrap();
    assert_eq!(bridge.recv()["id"], id);

    let mut ack = accept();
    let request = json(&read_line_with_timeout(&mut ack, Duration::from_secs(2)).unwrap());
    assert_eq!(request["op"], "ack_delivery");
    writeln!(
        bridge.child.stdin.as_mut().unwrap(),
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id}
        })
    )
    .unwrap();
    let ping = bridge.send("ping", serde_json::json!({}));
    assert_eq!(bridge.recv()["id"], ping);
    let held = read_line_with_timeout(&mut ack, Duration::from_millis(250));
    assert!(
        matches!(&held, Err(error) if error.kind() == std::io::ErrorKind::TimedOut),
        "late cancellation dropped the acknowledgment connection: {held:?}"
    );
    writeln!(ack.get_mut(), "{{\"ok\":true}}").unwrap();
}

#[test]
fn mcp_stdio_drains_requests_after_eof() {
    let mut bridge = McpClient::from_command(
        env!("CARGO_BIN_EXE_drover"),
        &[
            "mcp".into(),
            "--socket".into(),
            "/nonexistent-drover-test.sock".into(),
            "--run".into(),
            "test".into(),
        ],
    );
    let ids: std::collections::HashSet<_> = (0..16)
        .map(|_| bridge.send("ping", serde_json::json!({})))
        .collect();
    drop(bridge.child.stdin.take());
    let replies: std::collections::HashSet<_> = (0..ids.len())
        .map(|_| bridge.recv()["id"].as_u64().unwrap())
        .collect();
    assert_eq!(replies, ids);
    wait_until("MCP exit after draining", || {
        bridge.child.try_wait().unwrap().is_some()
    });
    assert!(bridge.child.try_wait().unwrap().unwrap().success());
}

#[test]
fn mcp_stdio_answers_after_a_non_utf8_line() {
    let mut bridge = McpClient::from_command(
        env!("CARGO_BIN_EXE_drover"),
        &[
            "mcp".into(),
            "--socket".into(),
            "/nonexistent-drover-test.sock".into(),
            "--run".into(),
            "test".into(),
        ],
    );
    bridge
        .child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&[0xff, b'\n'])
        .unwrap();
    let reply = bridge.recv();
    assert_eq!(reply["error"]["code"], -32700, "{reply}");
    let id = bridge.send("ping", serde_json::json!({}));
    assert_eq!(bridge.recv()["id"], id);
}

#[test]
fn launch_gives_the_agent_a_run_scoped_mcp_server_and_a_question_is_answered() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run_id = v["run"]["id"].as_str().unwrap().to_string();
    assert_eq!(v["run"]["status"], "running");

    // The agent is started with this run's MCP config, pre-approving only Drover's tools.
    let calls = std::fs::read_to_string(&log).unwrap();
    let cfg_path = dir.path().canonicalize().unwrap().join("state/mcp");
    let cfg = cfg_path.join(format!("{run_id}.json"));
    assert!(
        calls.contains(&format!("--mcp-config {}", cfg.display())),
        "{calls}"
    );
    assert!(calls.contains("--allowedTools mcp__drover"), "{calls}");

    let mut mcp = McpClient::from_config(cfg.to_str().unwrap());
    mcp.send(
        "initialize",
        serde_json::json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}),
    );
    let init = mcp.recv();
    assert_eq!(init["result"]["serverInfo"]["name"], "drover");
    writeln!(
        mcp.child.stdin.as_mut().unwrap(),
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .unwrap();
    mcp.send("tools/list", serde_json::json!({}));
    let names: Vec<_> = mcp.recv()["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        [
            "drover_wait",
            "drover_cancel_wait",
            "drover_send_message",
            "drover_work",
            "drover_report_push",
            "drover_report_artifact",
            "drover_report_status",
            "drover_ask_question",
            "drover_ask_question_batch",
            "drover_get_question_batch",
            "drover_withdraw_question",
            "drover_get_answer"
        ]
    );

    // Status shows on the run.
    let (err, _) = mcp.tool(
        "drover_report_status",
        serde_json::json!({"message":"Reading the repo"}),
    );
    assert!(!err);
    assert_eq!(
        run_view(&h, &cookie, &run_id)["reported_status"],
        "Reading the repo"
    );

    // The report-status skill's one-line convention is stored and shown whole.
    let line = "doing: wrote the failing test | next: implement it | blocked: no";
    let (err, _) = mcp.tool("drover_report_status", serde_json::json!({"message":line}));
    assert!(!err);
    assert_eq!(run_view(&h, &cookie, &run_id)["reported_status"], line);

    // Structured parts sit beside the message; the next report replaces them.
    let (err, _) = mcp.tool(
        "drover_report_status",
        serde_json::json!({"message":line,"doing":"wrote the test","blocked":"needs a token"}),
    );
    assert!(!err);
    let view = run_view(&h, &cookie, &run_id);
    assert_eq!(view["status_parts"]["doing"], "wrote the test");
    assert_eq!(view["status_parts"]["blocked"], "needs a token");
    assert_eq!(
        view["status_parts"]["blocked_since_ms"],
        view["reported_ms"]
    );
    let (err, _) = mcp.tool("drover_report_status", serde_json::json!({"message":line}));
    assert!(!err);
    assert!(run_view(&h, &cookie, &run_id)["status_parts"].is_null());

    // A live wait: the question appears, the owner answers, the call returns.
    let id = mcp.tool_send(
        "drover_ask_question",
        serde_json::json!({"question":"Which database?","choices":["sqlite","postgres"]}),
    );
    let q = wait_for_question(&h, &cookie);
    assert_eq!(q["status"], "waiting");
    assert_eq!(q["run_id"], run_id.as_str());
    let qid = q["id"].as_str().unwrap().to_string();
    let host = format!("127.0.0.1:{}", h.port);
    let path = format!("/api/questions/{qid}/answer");
    // Choices are suggestions: the owner's own text is accepted.
    let (st, _, _) = req(
        h.port,
        "POST",
        &path,
        &host,
        Some(&cookie),
        Some(r#"{"answer":"mongo"}"#),
    );
    assert_eq!(st, 200);
    let r = mcp.recv();
    assert_eq!(r["id"], id);
    let text = r["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("mongo") && text.contains(&qid), "{text}");
    // Delivery is confirmed once the result went out.
    poll_until_eq(
        "the first question to be delivered",
        || questions(&h, &cookie)[0]["status"].clone(),
        "delivered",
    );
    // A repeated submission returns the existing status and keeps the first answer.
    let (st, _, b) = req(
        h.port,
        "POST",
        &path,
        &host,
        Some(&cookie),
        Some(r#"{"answer":"sqlite"}"#),
    );
    assert_eq!(st, 200);
    assert_eq!(json(&b)["question"]["answer"], "mongo");
    assert_eq!(json(&b)["question"]["status"], "delivered");
}

#[test]
fn an_agent_withdraws_a_question_and_gets_any_saved_answer_instead() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run_id = v["run"]["id"].as_str().unwrap().to_string();
    let cfg = dir
        .path()
        .canonicalize()
        .unwrap()
        .join(format!("state/mcp/{run_id}.json"));
    let mut mcp = McpClient::from_config(cfg.to_str().unwrap());
    let ask = |mcp: &mut McpClient, text: &str| {
        let question = serde_json::json!({"question":text,"wait_seconds":0});
        assert!(!mcp.tool("drover_ask_question", question).0);
        questions(&h, &cookie)[0]["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let answer = |id: &str| {
        let host = format!("127.0.0.1:{}", h.port);
        let path = format!("/api/questions/{id}/answer");
        req(
            h.port,
            "POST",
            &path,
            &host,
            Some(&cookie),
            Some(r#"{"answer":"yes"}"#),
        )
    };

    let unwanted = ask(&mut mcp, "Still needed?");
    let (error, text) = mcp.tool(
        "drover_withdraw_question",
        serde_json::json!({"question_id":unwanted}),
    );
    assert!(!error && text.starts_with("1 question(s)"), "{text}");
    let shown = questions(&h, &cookie)[0].clone();
    assert_eq!(shown["status"], "withdrawn");
    assert_eq!(shown["text"], "Still needed?");
    let (status, _, body) = answer(&unwanted);
    assert_eq!(status, 400);
    assert!(body.contains("withdrew"), "{body}");
    let (_, text) = mcp.tool(
        "drover_get_answer",
        serde_json::json!({"question_id":unwanted}),
    );
    assert!(text.contains("You withdrew"), "{text}");

    let answered = ask(&mut mcp, "Ship it?");
    assert_eq!(answer(&answered).0, 200);
    let (error, text) = mcp.tool(
        "drover_withdraw_question",
        serde_json::json!({"question_id":answered}),
    );
    assert!(!error && text.contains("yes"), "{text}");
    poll_until_eq(
        "the returned answer to be delivered",
        || questions(&h, &cookie)[0]["status"].clone(),
        "delivered",
    );

    let (error, text) = mcp.tool("drover_withdraw_question", serde_json::json!({}));
    assert!(error && text.contains("exactly one"), "{text}");
}

#[test]
fn an_answer_saved_after_the_live_wait_ends_is_retrieved_by_question_id() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run_id = v["run"]["id"].as_str().unwrap().to_string();
    let cfg = dir
        .path()
        .canonicalize()
        .unwrap()
        .join(format!("state/mcp/{run_id}.json"));
    let mut mcp = McpClient::from_config(cfg.to_str().unwrap());

    // The live wait ends with no answer; the question stays open.
    let (err, text) = mcp.tool(
        "drover_ask_question",
        serde_json::json!({"question":"Ship it?","wait_seconds":1}),
    );
    assert!(!err);
    assert!(text.contains("No answer yet"), "{text}");
    let q = wait_for_question(&h, &cookie);
    assert_eq!(q["status"], "waiting");
    let qid = q["id"].as_str().unwrap().to_string();
    let (_, text) = mcp.tool("drover_get_answer", serde_json::json!({"question_id": qid}));
    assert!(text.contains("No answer yet"), "{text}");

    // The owner answers later: saved, not yet delivered.
    let host = format!("127.0.0.1:{}", h.port);
    let (st, _, _) = req(
        h.port,
        "POST",
        &format!("/api/questions/{qid}/answer"),
        &host,
        Some(&cookie),
        Some(r#"{"answer":"yes, ship"}"#),
    );
    assert_eq!(st, 200);
    assert_eq!(questions(&h, &cookie)[0]["status"], "answer_saved");

    // The saved answer survives a hub restart and is retrieved by ID, from a
    // new bridge (a new agent process in the same run).
    drop(mcp);
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h2 = start(dir.path(), "demo");
    let cookie2 = login(&h2);
    assert_eq!(questions(&h2, &cookie2)[0]["status"], "answer_saved");
    let mut mcp = McpClient::from_config(cfg.to_str().unwrap());
    let (err, text) = mcp.tool("drover_get_answer", serde_json::json!({"question_id": qid}));
    assert!(!err && text.contains("yes, ship"), "{text}");
    poll_until_eq(
        "the second hub's question to be delivered",
        || questions(&h2, &cookie2)[0]["status"].clone(),
        "delivered",
    );

    // Another run cannot read this run's question.
    let (_, v2) = launch(&h2, &cookie2, &ws, dir.path().to_str().unwrap());
    let other = v2["run"]["id"].as_str().unwrap();
    let cfg2 = dir
        .path()
        .canonicalize()
        .unwrap()
        .join(format!("state/mcp/{other}.json"));
    let mut mcp2 = McpClient::from_config(cfg2.to_str().unwrap());
    let (err, text) = mcp2.tool("drover_get_answer", serde_json::json!({"question_id": qid}));
    assert!(err && text.contains("has no question"), "{text}");
}

#[test]
fn a_cancelled_ask_leaves_the_saved_answer_undelivered_and_retrievable() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run_id = v["run"]["id"].as_str().unwrap();
    let cfg = dir
        .path()
        .canonicalize()
        .unwrap()
        .join(format!("state/mcp/{run_id}.json"));
    let mut mcp = McpClient::from_config(cfg.to_str().unwrap());

    // Ask with a long wait, then cancel the call as the CLI does on Esc.
    let call = mcp.tool_send(
        "drover_ask_question",
        serde_json::json!({"question":"Proceed?","wait_seconds":3600}),
    );
    let q = wait_for_question(&h, &cookie);
    let qid = q["id"].as_str().unwrap().to_string();
    writeln!(
        mcp.child.stdin.as_mut().unwrap(),
        r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{call}}}}}"#
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(300));

    // The answer is saved but never delivered to a call nobody is waiting on.
    let host = format!("127.0.0.1:{}", h.port);
    let (st, _, _) = req(
        h.port,
        "POST",
        &format!("/api/questions/{qid}/answer"),
        &host,
        Some(&cookie),
        Some(r#"{"answer":"go"}"#),
    );
    assert_eq!(st, 200);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(questions(&h, &cookie)[0]["status"], "answer_saved");

    // The agent can still retrieve it by ID on the same bridge.
    let (err, text) = mcp.tool("drover_get_answer", serde_json::json!({"question_id": qid}));
    assert!(!err && text.contains("go"), "{text}");
}

#[test]
fn status_artifact_syntax_is_preflighted_before_any_report_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let c = login(&h);
    let w = workstream(&h, &c);
    let (status, reply) = post(
        &h,
        &c,
        &format!("/api/workstreams/{w}/runs"),
        &serde_json::json!({"cwd":dir.path()}).to_string(),
    );
    assert_eq!(status, 200);
    let run = reply["run"]["id"].as_str().unwrap();
    wait_until("reporting run", || {
        run_view(&h, &c, run)["status"] == "running"
    });
    let configs = dir.path().join("mcp-test");
    drover::mcp::launch_args(
        &configs,
        std::path::Path::new(env!("CARGO_BIN_EXE_drover")),
        &hub_socket(dir.path()),
        run,
    )
    .unwrap();
    let mut mcp = McpClient::from_config(configs.join(format!("{run}.json")).to_str().unwrap());
    let good = |id: &str| serde_json::json!({"report_id":id,"reference":{"kind":"url","url":format!("https://example.test/{id}")}});
    let (error,_)=mcp.tool("drover_report_status",serde_json::json!({"message":"PR ready","artifacts":[good("one"),{"report_id":"bad","reference":{"kind":"url","url":"ftp://bad.example/x"}},good("two")]}));
    assert!(error);
    assert!(
        run_view(&h, &c, run)["reported_status"].is_null(),
        "invalid artifact syntax partially saved the status"
    );
    assert!(get(&h, &c, "/api/artifacts")["artifact_data"]["artifacts"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(
        mcp.tool(
            "drover_report_status",
            serde_json::json!({"message":"Bad array","artifacts":{}})
        )
        .0
    );
    assert!(run_view(&h, &c, run)["reported_status"].is_null());
    assert!(
        !mcp.tool(
            "drover_report_status",
            serde_json::json!({"message":"Ready","artifacts":[good("one"),good("two")]})
        )
        .0
    );
    assert_eq!(
        get(&h, &c, "/api/artifacts")["artifact_data"]["artifacts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let mut conflict = good("one");
    conflict["reference"]["url"] = serde_json::json!("https://example.test/conflict");
    let (error,summary)=mcp.tool("drover_report_status",serde_json::json!({"message":"Runtime partial","artifacts":[good("three"),conflict,good("four")]}));
    assert!(error);
    assert_eq!(
        get(&h, &c, "/api/artifacts")["artifact_data"]["artifacts"]
            .as_array()
            .unwrap()
            .len(),
        4,
        "runtime refusal silently dropped later artifacts"
    );
    assert!(
        summary.contains("Status already reported; do not resend it")
            && summary.contains("Only the refused artifacts need resending")
            && summary.contains("three")
            && summary.contains("four")
            && summary.contains("one"),
        "partial result did not explain what applied: {summary}"
    );
}

#[test]
fn all_cli_adapters_launch_report_and_answer_with_scoped_mcp() {
    for cli in ["claude", "codex", "opencode"] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let h = start_with(
            dir.path(),
            "demo",
            &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
        );
        let cookie = login(&h);
        let ws = workstream(&h, &cookie);
        let (status, response) = post(
            &h,
            &cookie,
            &format!("/api/workstreams/{ws}/runs"),
            &serde_json::json!({"cwd":dir.path(),"cli":cli}).to_string(),
        );
        assert_eq!(status, 200, "{response}");
        let id = response["run"]["id"].as_str().unwrap();
        let r = poll_until("the run to be running", || {
            let r = run_view(&h, &cookie, id);
            if r["status"] == "running" {
                Ok(r)
            } else {
                Err(r)
            }
        });
        assert_eq!(r["cli"], cli);
        let calls = std::fs::read_to_string(&log).unwrap();
        let start = calls
            .lines()
            .find(|line| line.contains(&format!("agent start {id} ")))
            .unwrap();
        let mut mcp = if cli == "claude" {
            let config = start
                .split("--mcp-config ")
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            McpClient::from_config(config)
        } else {
            let (command, args) = if cli == "codex" {
                let command: String = serde_json::from_str(
                    start
                        .split("mcp_servers.drover.command=")
                        .nth(1)
                        .unwrap()
                        .split(" -c ")
                        .next()
                        .unwrap(),
                )
                .unwrap();
                let args: Vec<String> = serde_json::from_str(
                    start
                        .split("mcp_servers.drover.args=")
                        .nth(1)
                        .unwrap()
                        .split(" -c ")
                        .next()
                        .unwrap(),
                )
                .unwrap();
                (command, args)
            } else {
                let config: serde_json::Value = serde_json::from_str(
                    calls
                        .lines()
                        .find(|line| line.contains("tab create") && line.contains(id))
                        .unwrap()
                        .split("OPENCODE_CONFIG_CONTENT=")
                        .nth(1)
                        .unwrap(),
                )
                .unwrap();
                let command = config["mcp"]["servers"]["drover"]["command"]
                    .as_array()
                    .unwrap();
                (
                    command[0].as_str().unwrap().to_owned(),
                    command[1..]
                        .iter()
                        .map(|a| a.as_str().unwrap().to_owned())
                        .collect(),
                )
            };
            let expected: Vec<String> = vec![
                "mcp".into(),
                "--socket".into(),
                hub_socket(dir.path())
                    .canonicalize()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .into(),
                "--run".into(),
                id.into(),
            ];
            assert_eq!(
                args, expected,
                "actual launched MCP command has the wrong scope for {cli}"
            );
            McpClient::from_command(&command, &args)
        };
        assert!(
            !mcp.tool(
                "drover_report_status",
                serde_json::json!({"message":"Adapter ready"})
            )
            .0
        );
        mcp.tool_send(
            "drover_ask_question",
            serde_json::json!({"question":"Adapter choice?","choices":["yes","no"]}),
        );
        let q = wait_for_question(&h, &cookie);
        let qid = q["id"].as_str().unwrap();
        assert_eq!(
            post(
                &h,
                &cookie,
                &format!("/api/questions/{qid}/answer"),
                r#"{"answer":"yes"}"#
            )
            .0,
            200
        );
        let answer = mcp.recv();
        assert!(answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("yes"));
        let calls = std::fs::read_to_string(log).unwrap();
        assert!(calls.contains(&format!("--kind {cli}")), "{calls}");
        if cli == "codex" {
            assert!(calls.contains("mcp_servers.drover.command="));
            assert!(calls.contains("tool_timeout_sec=3700"));
        }
        if cli == "opencode" {
            assert!(calls.contains("--env OPENCODE_CONFIG_CONTENT="));
            assert!(calls.contains("--standalone"));
        }
    }
}

#[test]
fn native_trust_checks_identity_exact_request_and_deduplicates_input() {
    for allow in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let trust = dir.path().join("trust");
        let panes = dir.path().join("panes");
        let log = dir.path().join("log");
        std::fs::write(&trust, format!("Directory: {}\n", dir.path().display())).unwrap();
        let snapshot = serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_status":"blocked"}]});
        write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
        let h = start_with(
            dir.path(),
            "demo",
            &[
                ("FAKE_HERDR_TRUST", trust.to_str().unwrap()),
                ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
                ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ],
        );
        let cookie = login(&h);
        let ws = workstream(&h, &cookie);
        let (_, v) = post(
            &h,
            &cookie,
            &format!("/api/workstreams/{ws}/runs"),
            &serde_json::json!({"cwd":dir.path()}).to_string(),
        );
        let id = v["run"]["id"].as_str().unwrap();
        let request = poll_until("a trust request on the run", || {
            let r = run_view(&h, &cookie, id);
            match r["trust_request_id"].as_str() {
                Some(req) => Ok(req.to_string()),
                None => Err(r),
            }
        });
        let path = format!("/api/runs/{id}/trust");
        let body = serde_json::json!({"request_id":request,"allow":allow}).to_string();
        assert_eq!(
            post(
                &h,
                &cookie,
                &path,
                &serde_json::json!({"request_id":"stale","allow":allow}).to_string()
            )
            .0,
            400
        );
        let mut reused = snapshot.clone();
        reused["panes"][0]["terminal_id"] = serde_json::json!("other");
        write_pane_snapshot(&panes, reused.to_string()).unwrap();
        assert_eq!(post(&h, &cookie, &path, &body).0, 400);
        write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
        assert_eq!(post(&h, &cookie, &path, &body).0, 200);
        assert_eq!(post(&h, &cookie, &path, &body).0, 200);
        // The fixture remains Claude-ready even for Exit: model the race in
        // which an in-pane Trust choice won. Exit must report a conflict.
        let r = poll_until("the run to be running after the trust decision", || {
            let r = run_view(&h, &cookie, id);
            if r["status"] == "running" {
                Ok(r)
            } else {
                Err(r)
            }
        });
        assert_eq!(
            r["trust_decision"]["outcome"],
            if allow { "confirmed" } else { "conflicted" }
        );

        let calls = std::fs::read_to_string(log).unwrap();
        assert_eq!(
            calls
                .lines()
                .filter(|l| l.contains("agent send-keys"))
                .count(),
            1,
            "{calls}"
        );
        assert!(
            calls.contains(if allow {
                "agent send-keys w1:p9 down enter"
            } else {
                "agent send-keys w1:p9 enter"
            }),
            "{calls}"
        );
    }
}

#[test]
fn saved_answer_wakes_only_verified_idle_session_once_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes");
    let log = dir.path().join("log");
    let snapshot = serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"codex","agent_session":null,"agent_status":"working"}]});
    write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
    let envs = [
        ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ("FAKE_HERDR_PROMPT_FAIL", "1"),
    ];
    let mut h = start_with(dir.path(), "demo", &envs);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":dir.path(),"cli":"codex"}).to_string(),
    );
    let id = v["run"]["id"].as_str().unwrap();
    poll_until_eq(
        "the run to be running",
        || run_view(&h, &cookie, id)["status"].clone(),
        "running",
    );
    let cfgdir = dir.path().join("test-mcp");
    drover::mcp::launch_args(
        &cfgdir,
        std::path::Path::new(env!("CARGO_BIN_EXE_drover")),
        &hub_socket(dir.path()),
        id,
    )
    .unwrap();
    let mut mcp = McpClient::from_config(cfgdir.join(format!("{id}.json")).to_str().unwrap());
    let mut reported = snapshot.clone();
    reported["panes"][0]["agent_session"] = serde_json::json!("session-21");
    write_pane_snapshot(&panes, reported.to_string()).unwrap();
    assert!(
        !mcp.tool(
            "drover_report_status",
            serde_json::json!({"message":"First turn"})
        )
        .0
    );
    assert_eq!(run_view(&h, &cookie, id)["agent_session"], "session-21");
    assert!(mcp
        .tool(
            "drover_ask_question",
            serde_json::json!({"question":"Wake?","wait_seconds":0})
        )
        .1
        .contains("No answer yet"));
    let q = wait_for_question(&h, &cookie);
    let qid = q["id"].as_str().unwrap();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/questions/{qid}/answer"),
            r#"{"answer":"saved"}"#
        )
        .0,
        200
    );
    let mut reused = snapshot.clone();
    reused["panes"][0]["agent_status"] = serde_json::json!("idle");
    reused["panes"][0]["agent_session"] = serde_json::json!("replacement");
    write_pane_snapshot(&panes, reused.to_string()).unwrap();
    assert_call_counts_stay(&log, &[("agent prompt", 0)]);
    assert!(!std::fs::read_to_string(&log)
        .unwrap()
        .contains("agent prompt"));
    reused["panes"][0]["agent_session"] = serde_json::json!("session-21");
    write_pane_snapshot(&panes, reused.to_string()).unwrap();
    poll_until_eq(
        "the question's wake outcome to be delivery_unknown",
        || questions(&h, &cookie)[0]["wake_outcome"].clone(),
        "delivery_unknown",
    );
    assert_eq!(questions(&h, &cookie)[0]["status"], "answer_saved");
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h = start_with(dir.path(), "demo", &envs);
    assert_call_counts_stay(&log, &[("agent prompt", 1)]);
    assert_eq!(
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|l| l.contains("agent prompt"))
            .count(),
        1
    );
    assert!(mcp
        .tool("drover_get_answer", serde_json::json!({"question_id":qid}))
        .1
        .contains("saved"));
    drop(h);
}

#[test]
fn unsupported_startup_native_request_is_answerable_from_the_pane_view() {
    let dir = tempfile::tempdir().unwrap();
    let screen = dir.path().join("screen");
    std::fs::write(&screen, "Trust this folder?").unwrap();
    let log = dir.path().join("herdr.log");
    let panes = dir.path().join("panes");
    write_pane_snapshot(&panes,serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"codex","agent_status":"blocked"}]}).to_string()).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
            ("FAKE_HERDR_NOT_READY", "1"),
            ("FAKE_HERDR_CLI", "codex"),
            ("FAKE_HERDR_SCREEN", screen.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":dir.path(),"cli":"codex"}).to_string(),
    );
    let id = v["run"]["id"].as_str().unwrap();
    let r = poll_until("the run to be running", || {
        let r = run_view(&h, &cookie, id);
        if r["status"] == "running" {
            Ok(r)
        } else {
            Err(r)
        }
    });
    assert_eq!(r["native_blocked"], true);
    assert_eq!(r["verification"]["controls"], serde_json::json!(["focus"]));
    assert!(r["trust_request_id"].is_null());

    let read = get(&h, &cookie, &format!("/api/runs/{id}/screen"));
    assert_eq!(read["screen"], "Trust this folder?");
    let (status, _) = post(
        &h,
        &cookie,
        &format!("/api/runs/{id}/input"),
        &serde_json::json!({"identity":read["identity"],"text":"","keys":["enter"]}).to_string(),
    );
    assert_eq!(status, 200);
    assert_eq!(count(&log, "demo agent send-keys w1:p9 enter"), 1);
}

#[test]
fn startup_mcp_pins_session_before_readiness_and_missing_observation_does_not_clear_it() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes");
    let log = dir.path().join("calls");
    let mut snapshot = serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"codex","agent_session":"first-session","agent_status":"working"}]});
    write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
            ("FAKE_HERDR_START_DELAY", "3"),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":dir.path(),"cli":"codex"}).to_string(),
    );
    let id = v["run"]["id"].as_str().unwrap();
    let r = poll_until_every(
        "the run to get a pane",
        Duration::from_secs(10),
        Duration::from_millis(20),
        || {
            let r = run_view(&h, &cookie, id);
            if r["pane_id"].is_null() {
                Err(r)
            } else {
                Ok(r)
            }
        },
    );
    assert_eq!(r["status"], "launching");
    let cfgdir = dir.path().join("bridge");
    drover::mcp::launch_args(
        &cfgdir,
        std::path::Path::new(env!("CARGO_BIN_EXE_drover")),
        &hub_socket(dir.path()),
        id,
    )
    .unwrap();
    let mut mcp = McpClient::from_config(cfgdir.join(format!("{id}.json")).to_str().unwrap());
    assert!(
        !mcp.tool(
            "drover_report_status",
            serde_json::json!({"message":"Startup report"})
        )
        .0
    );
    assert_eq!(run_view(&h, &cookie, id)["agent_session"], "first-session");
    assert!(mcp
        .tool(
            "drover_ask_question",
            serde_json::json!({"question":"Startup question?","wait_seconds":0})
        )
        .1
        .contains("No answer yet"));
    let q = wait_for_question(&h, &cookie);
    let qid = q["id"].as_str().unwrap();
    snapshot["panes"][0]["agent_session"] = serde_json::Value::Null;
    write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/questions/{qid}/answer"),
            r#"{"answer":"yes"}"#
        )
        .0,
        200
    );
    let r = poll_until("the run to be running", || {
        let r = run_view(&h, &cookie, id);
        if r["status"] == "running" {
            Ok(r)
        } else {
            Err(r)
        }
    });
    assert_eq!(r["agent_session"], "first-session");
    snapshot["panes"][0]["agent_session"] = serde_json::json!("first-session");
    snapshot["panes"][0]["agent_status"] = serde_json::json!("idle");
    write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
    poll_until_eq(
        "the question's wake outcome to be submitted",
        || questions(&h, &cookie)[0]["wake_outcome"].clone(),
        "submitted",
    );
    assert_eq!(
        std::fs::read_to_string(log)
            .unwrap()
            .lines()
            .filter(|l| l.contains("agent prompt"))
            .count(),
        1
    );
}

#[test]
fn restarting_on_another_named_herdr_server_refuses_wake_and_controls_for_old_runs() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes");
    let log = dir.path().join("calls");
    let mut snapshot = serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"codex","agent_session":"same-session-id","agent_status":"working"}]});
    write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
    let envs = [
        ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ("FAKE_HERDR_ALLOW_SESSION", "other-server"),
    ];
    let mut h = start_with(dir.path(), "demo", &envs);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":dir.path(),"cli":"codex"}).to_string(),
    );
    let id = v["run"]["id"].as_str().unwrap();
    poll_until_eq(
        "the run to be running",
        || run_view(&h, &cookie, id)["status"].clone(),
        "running",
    );
    let cfgdir = dir.path().join("bridge");
    drover::mcp::launch_args(
        &cfgdir,
        std::path::Path::new(env!("CARGO_BIN_EXE_drover")),
        &hub_socket(dir.path()),
        id,
    )
    .unwrap();
    let mut mcp = McpClient::from_config(cfgdir.join(format!("{id}.json")).to_str().unwrap());
    mcp.tool(
        "drover_ask_question",
        serde_json::json!({"question":"Old server question?","wait_seconds":0}),
    );
    let q = wait_for_question(&h, &cookie);
    let qid = q["id"].as_str().unwrap();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/questions/{qid}/answer"),
            r#"{"answer":"yes"}"#
        )
        .0,
        200
    );
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    snapshot["panes"][0]["agent_status"] = serde_json::json!("idle");
    write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
    let h = start_with(dir.path(), "other-server", &envs);
    let cookie = login(&h);
    assert_eq!(
        run_view(&h, &cookie, id)["verification"]["state"],
        "unverified"
    );
    assert_eq!(
        post(&h, &cookie, &format!("/api/runs/{id}/focus"), "").0,
        400
    );
    assert_call_counts_stay(&log, &[("agent prompt", 0)]);
    assert!(questions(&h, &cookie)[0]["wake_outcome"].is_null());
    assert!(!std::fs::read_to_string(log)
        .unwrap()
        .contains("agent prompt"));
}

#[test]
fn owner_can_acknowledge_exact_uncertain_inputs_without_resending_or_claiming_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    let w = store.create_workstream(&p.id, "W").unwrap();
    let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    store
        .update_run(&run.id, |r| {
            r.status = drover::state::RunStatus::Unknown;
            r.launch_prompt_outcome = Some(drover::state::InputOutcome::DeliveryUnknown);
            r.trust_decision = Some(drover::state::TrustDecision {
                request_id: "request-a".into(),
                allow: true,
                outcome: drover::state::InputOutcome::DeliveryUnknown,
            });
        })
        .unwrap();
    drop(store);
    let mut h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let path = format!("/api/runs/{}/uncertainty/ack", run.id);
    let request = serde_json::json!({"expected":["initial_task","trust:request-a"]}).to_string();
    let response = req(
        h.port,
        "POST",
        &path,
        &format!("127.0.0.1:{}", h.port),
        Some(&cookie),
        Some(&request),
    );
    assert_eq!(
        response.0, 200,
        "owner cannot acknowledge an inspected uncertain input"
    );
    let acknowledged = run_view(&h, &cookie, &run.id);
    assert_eq!(
        acknowledged["delivery_acknowledgements"],
        serde_json::json!(["initial_task", "trust:request-a"])
    );
    assert_eq!(acknowledged["launch_prompt_outcome"], "delivery_unknown");
    assert_eq!(
        acknowledged["trust_decision"]["outcome"],
        "delivery_unknown"
    );
    assert_eq!(post(&h, &cookie, &path, &request).0, 200);
    let events = get(&h, &cookie, "/api/ledger");
    assert_eq!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"] == "input_uncertainty_acknowledged")
            .count(),
        1
    );
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    drop(h);
    let mut store = open_store(dir.path());
    assert_eq!(
        serde_json::to_value(&store.data.runs[0]).unwrap()["delivery_acknowledgements"],
        serde_json::json!(["initial_task", "trust:request-a"])
    );
    store
        .update_run(&run.id, |r| {
            r.trust_decision.as_mut().unwrap().request_id = "request-b".into()
        })
        .unwrap();
    drop(store);
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    assert_eq!(
        post(&h, &cookie, &path, &request).0,
        400,
        "a stale acknowledgement hid a new uncertain request"
    );
    assert_eq!(
        run_view(&h, &cookie, &run.id)["trust_decision"]["outcome"],
        "delivery_unknown"
    );
    assert_eq!(count(&log, "agent send-keys"), 0);
    assert_eq!(count(&log, "agent prompt"), 0);
}

#[test]
fn uncertain_initial_workflow_prompt_is_not_repeated_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let panes = dir.path().join("panes");
    write_pane_snapshot(&panes,serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"first-conversation","agent_status":"idle"}]}).to_string()).unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    let ws = store.create_workstream(&p.id, "W").unwrap();
    store
        .configure_project(
            &p.id,
            Some("local".into()),
            [("local".into(), dir.path().to_str().unwrap().into())].into(),
        )
        .unwrap();
    let f = store
        .save_workflow(
            &p.id,
            None,
            drover::workflow::WorkflowFields {
                name: "F".into(),
                instructions: "First line\nSecond line".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let options = drover::workflow::LaunchOptions {
        workflow_id: f.id,
        prompt: "Final task".into(),
        ..Default::default()
    };
    let expected = drover::workflow::resolve(&store.data, &ws.id, &options).unwrap();
    drop(store);
    let envs = [
        ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ("FAKE_HERDR_PROMPT_FAIL", "1"),
    ];
    let mut h = start_with(dir.path(), "demo", &envs);
    let cookie = login(&h);
    let (st, r) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{}/workflow-runs", ws.id),
        &serde_json::json!({"request_id":"uncertain-initial","options":options,"expected":expected}).to_string(),
    );
    assert_eq!(st, 200, "{r}");
    let id = r["run"]["id"].as_str().unwrap();
    poll_until_eq(
        "the launch prompt outcome to be delivery_unknown",
        || run_view(&h, &cookie, id)["launch_prompt_outcome"].clone(),
        "delivery_unknown",
    );
    let count = || {
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|line| line.contains("agent prompt"))
            .count()
    };
    assert_eq!(count(), 1);
    assert!(std::fs::read_to_string(&log)
        .unwrap()
        .contains("First line\nSecond line\n\nFinal task"));
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    drop(h);
    h = start_with(dir.path(), "demo", &envs);
    let cookie = login(&h);
    assert_eq!(
        run_view(&h, &cookie, id)["launch_prompt_outcome"],
        "delivery_unknown"
    );
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(count(), 1);
    assert_eq!(
        run_view(&h, &cookie, id)["agent_session"],
        "first-conversation"
    );
}

fn background_state(dir: &std::path::Path) -> serde_json::Value {
    std::fs::read(state_file(dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(serde_json::json!({}))
}

#[test]
fn background_local_observation_ages_native_requests_before_any_owner_poll() {
    let dir = tempfile::tempdir().unwrap();
    let panes_path = dir.path().join("panes.json");
    let mut panes = serde_json::json!({"panes":[{"pane_id":"p1","terminal_id":"t1","agent":"claude","agent_session":"s1","agent_status":"working"},{"pane_id":"p2","terminal_id":"t2","agent":"claude","agent_session":"s2","agent_status":"working"}]});
    write_pane_snapshot(&panes_path, panes.to_string()).unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    let w = store.create_workstream(&p.id, "W").unwrap();
    let mut ids = Vec::new();
    for n in [2, 1] {
        let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = drover::state::RunStatus::Running;
                r.pane_id = Some(format!("p{n}"));
                r.terminal_id = Some(format!("t{n}"));
                r.agent_session = Some(format!("s{n}"));
            })
            .unwrap();
        ids.push(run.id);
    }
    drop(store);
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_PANES", panes_path.to_str().unwrap())],
    );
    let attention = |id: &str| {
        background_state(dir.path())["runs"]
            .as_array()
            .and_then(|rs| rs.iter().find(|r| r["id"] == id))
            .and_then(|r| r["attention_since_ms"].as_u64())
    };
    panes["panes"][0]["agent_status"] = serde_json::json!("blocked");
    write_pane_snapshot(&panes_path, panes.to_string()).unwrap();
    wait_until("background age of first native prompt", || {
        attention(&ids[1]).is_some()
    });
    let first = attention(&ids[1]).unwrap();
    assert!(attention(&ids[0]).is_none());
    panes["panes"][1]["agent_status"] = serde_json::json!("blocked");
    write_pane_snapshot(&panes_path, panes.to_string()).unwrap();
    wait_until("background age of second native prompt", || {
        attention(&ids[0]).is_some()
    });
    assert!(first < attention(&ids[0]).unwrap());
    let cookie = login(&h);
    let views = get(&h, &cookie, "/api/run-summaries/v1");
    let first_view = views["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == ids[1])
        .unwrap();
    assert_eq!(first_view["attention_since_ms"], first);
}

#[test]
fn background_local_observation_separates_outages_that_recover_without_owner_polls() {
    let dir = tempfile::tempdir().unwrap();
    let outage = dir.path().join("offline");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_OUTAGE", outage.to_str().unwrap())],
    );
    let cookie = login(&h);
    std::fs::write(&outage, "").unwrap();
    wait_until("background local outage", || {
        background_state(dir.path())["host_outages"]["demo"]["id"].is_string()
    });
    let first = background_state(dir.path())["host_outages"]["demo"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/host-warning/dismiss",
            &serde_json::json!({"outage_id":first}).to_string()
        )
        .0,
        200
    );
    std::fs::remove_file(&outage).unwrap();
    wait_until("background reconnect", || {
        background_state(dir.path())["host_outages"]["demo"].is_null()
    });
    std::fs::write(&outage, "").unwrap();
    wait_until("new background outage", || {
        background_state(dir.path())["host_outages"]["demo"]["id"]
            .as_str()
            .is_some_and(|id| id != first)
    });
    assert_eq!(
        background_state(dir.path())["host_outages"]["demo"]["dismissed"],
        false
    );
}

#[test]
fn mcp_batch_answers_notes_subset_and_idempotent_http_save() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run = v["run"]["id"].as_str().unwrap();
    let config = dir
        .path()
        .canonicalize()
        .unwrap()
        .join(format!("state/mcp/{run}.json"));
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    let request = serde_json::json!({"request_id":"batch-one","questions":[{"text":"First?","choices":["a","b"],"recommendation":"a"},{"text":"Second?"}]});
    let (error, text) = mcp.tool("drover_ask_question_batch", request.clone());
    assert!(!error, "{text}");
    let result: serde_json::Value = serde_json::from_str(&text).unwrap();
    let view = &result["view"];
    let batch = view["batch"]["id"].as_str().unwrap();
    let qid = view["questions"][0]["id"].as_str().unwrap();
    let (error, retry) = mcp.tool("drover_ask_question_batch", request);
    assert!(!error);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&retry).unwrap()["view"]["batch"]["id"],
        batch
    );
    let payload = serde_json::json!({"request_id":"answer-one","version":1,"answers":[{"question_id":qid,"answer":"b","note":"individual note"}],"shared_note":"shared note"});
    let host = format!("127.0.0.1:{}", h.port);
    let path = format!("/api/question-batches/{batch}/answer");
    for _ in 0..2 {
        let (status, _, body) = req(
            h.port,
            "POST",
            &path,
            &host,
            Some(&cookie),
            Some(&payload.to_string()),
        );
        assert_eq!(status, 200, "{body}");
    }
    let mut altered = payload.clone();
    altered["answers"][0]["answer"] = serde_json::json!("a");
    assert_eq!(
        req(
            h.port,
            "POST",
            &path,
            &host,
            Some(&cookie),
            Some(&altered.to_string())
        )
        .0,
        400
    );
    let (error, text) = mcp.tool(
        "drover_get_question_batch",
        serde_json::json!({"batch_id":batch}),
    );
    assert!(!error, "{text}");
    let received: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(received["questions"][0]["text"], "First?");
    assert_eq!(received["questions"][0]["answer"], "b");
    assert_eq!(received["questions"][0]["note"], "individual note");
    assert_eq!(received["questions"][0]["shared_note"], "shared note");
    assert_eq!(received["questions"][1]["status"], "waiting");
    poll_until_every(
        "the batch question to be delivered",
        Duration::from_secs(1),
        Duration::from_millis(20),
        || {
            let all = questions(&h, &cookie);
            if all
                .as_array()
                .unwrap()
                .iter()
                .any(|q| q["id"] == qid && q["status"] == "delivered")
            {
                Ok(())
            } else {
                Err(all)
            }
        },
    );
}

/// Synthetic proof: a real hub process and the synthetic Herdr fixture, driven
/// over the hub socket. The HTTP routes are not part of this slice.
mod owner_prompts {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;

    fn op(dir: &std::path::Path, request: serde_json::Value) -> serde_json::Value {
        let mut stream = UnixStream::connect(hub_socket(dir)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        writeln!(stream, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        json(&line)
    }
    fn states(dir: &std::path::Path) -> Vec<String> {
        op(
            dir,
            serde_json::json!({"op":"owner_prompts","run_id":"run-a"}),
        )["owner_prompts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                format!(
                    "{}:{}",
                    p["request_id"].as_str().unwrap(),
                    p["state"].as_str().unwrap()
                )
            })
            .collect()
    }
    fn wait_for(dir: &std::path::Path, want: &[&str]) {
        poll_until_every(
            &format!("prompt states {want:?}"),
            Duration::from_secs(20),
            Duration::from_millis(200),
            || {
                let got = states(dir);
                if got == want {
                    Ok(())
                } else {
                    Err(got)
                }
            },
        );
    }

    #[test]
    fn queued_prompts_wait_for_idle_resume_after_restart_and_are_never_sent_twice() {
        let dir = tempfile::tempdir().unwrap();
        let panes = dir.path().join("panes.json");
        let log = dir.path().join("herdr.log");
        let write_panes = |status: &str| {
            std::fs::write(
                &panes,
                serde_json::json!({"panes":[{"pane_id":"w1:p1","terminal_id":"term_a","agent":"claude","agent_session":"sess-1","agent_status":status}]}).to_string(),
            )
            .unwrap();
        };
        write_panes("working");
        std::fs::write(
            state_file(dir.path()),
            serde_json::json!({
                "projects":[{"id":"p","name":"P"}],
                "workstreams":[{"id":"w","project_id":"p","name":"W"}],
                "runs":[{"id":"run-a","workstream_id":"w","cli":"claude","cwd":"/tmp","status":"running","detail":"Fixture","herdr_session":"demo","pane_id":"w1:p1","terminal_id":"term_a","agent_session":"sess-1","created_ms":1}]
            })
            .to_string(),
        )
        .unwrap();
        let env = [
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ];
        let hub = start_with(dir.path(), "demo", &env);
        for (id, text) in [("req-1", "first prompt"), ("req-2", "second prompt")] {
            let reply = op(
                dir.path(),
                serde_json::json!({"op":"queue_owner_prompt","run_id":"run-a","request_id":id,"content":text}),
            );
            assert_eq!(reply["ok"], true, "{reply}");
        }
        assert_eq!(states(dir.path()), ["req-1:queued", "req-2:queued"]);
        let again = op(
            dir.path(),
            serde_json::json!({"op":"queue_owner_prompt","run_id":"run-a","request_id":"req-1","content":"first prompt"}),
        );
        assert_eq!(
            again["owner_prompts"].as_array().unwrap().len(),
            2,
            "{again}"
        );
        drop(hub);
        // A restart keeps the queue and sends nothing while the run is busy.
        let hub = start_with(dir.path(), "demo", &env);
        assert_eq!(states(dir.path()), ["req-1:queued", "req-2:queued"]);
        write_panes("idle");
        wait_for(dir.path(), &["req-1:submitted", "req-2:queued"]);
        // A submitted head holds the queue until a turn is observed.
        write_panes("working");
        wait_for(dir.path(), &["req-1:delivered", "req-2:queued"]);
        write_panes("idle");
        wait_for(dir.path(), &["req-1:delivered", "req-2:submitted"]);
        drop(hub);
        // Submitted prompts stay submitted and are never sent again.
        let _hub = start_with(dir.path(), "demo", &env);
        std::thread::sleep(Duration::from_secs(5));
        assert_eq!(states(dir.path()), ["req-1:delivered", "req-2:submitted"]);
        let sent = std::fs::read_to_string(&log).unwrap();
        let prompts: Vec<_> = sent
            .lines()
            .filter(|l| l.contains("agent prompt"))
            .collect();
        assert_eq!(prompts.len(), 2, "{prompts:?}");
        assert!(prompts[0].contains("first prompt") && prompts[1].contains("second prompt"));
        let detail = op(
            dir.path(),
            serde_json::json!({"op":"run_detail_v1","run_id":"run-a"}),
        );
        assert_eq!(
            detail["run"]["owner_prompts"].as_array().unwrap().len(),
            2,
            "{detail}"
        );
        let summary = op(dir.path(), serde_json::json!({"op":"run_summaries_v1"}));
        assert!(!summary.to_string().contains("first prompt"), "{summary}");
        let ledger = std::fs::read_to_string(ledger_file(dir.path())).unwrap();
        assert!(
            !ledger.contains("first prompt") && ledger.contains("owner_prompt"),
            "{ledger}"
        );
    }

    #[test]
    fn an_edited_queued_prompt_keeps_its_place_survives_restart_and_sends_the_new_text_once() {
        let dir = tempfile::tempdir().unwrap();
        let panes = dir.path().join("panes.json");
        let log = dir.path().join("herdr.log");
        let write_panes = |status: &str| {
            std::fs::write(
                &panes,
                serde_json::json!({"panes":[{"pane_id":"w1:p1","terminal_id":"term_a","agent":"claude","agent_session":"sess-1","agent_status":status}]}).to_string(),
            )
            .unwrap();
        };
        write_panes("working");
        std::fs::write(
            state_file(dir.path()),
            serde_json::json!({
                "projects":[{"id":"p","name":"P"}],
                "workstreams":[{"id":"w","project_id":"p","name":"W"}],
                "runs":[{"id":"run-a","workstream_id":"w","cli":"claude","cwd":"/tmp","status":"running","detail":"Fixture","herdr_session":"demo","pane_id":"w1:p1","terminal_id":"term_a","agent_session":"sess-1","created_ms":1}]
            })
            .to_string(),
        )
        .unwrap();
        let env = [
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ];
        let hub = start_with(dir.path(), "demo", &env);
        for (id, text) in [("req-1", "first prompt"), ("req-2", "second prompt")] {
            op(
                dir.path(),
                serde_json::json!({"op":"queue_owner_prompt","run_id":"run-a","request_id":id,"content":text}),
            );
        }
        let edited = op(
            dir.path(),
            serde_json::json!({"op":"edit_owner_prompt","run_id":"run-a","request_id":"req-1","content":"EDITED_TEXT"}),
        );
        assert_eq!(edited["ok"], true, "{edited}");
        assert_eq!(edited["owner_prompts"][0]["request_id"], "req-1");
        assert_eq!(edited["owner_prompts"][0]["revision"], 1);
        assert_eq!(edited["owner_prompts"][0]["content"], "EDITED_TEXT");
        assert_eq!(
            edited["owner_prompts"][1]
                .get("revision")
                .and_then(|v| v.as_u64()),
            Some(0)
        );
        let refused = op(
            dir.path(),
            serde_json::json!({"op":"edit_owner_prompt","run_id":"run-a","request_id":"req-1","content":"x\u{1b}"}),
        );
        assert_eq!(refused["ok"], false, "{refused}");
        drop(hub);
        let _hub = start_with(dir.path(), "demo", &env);
        let after = op(
            dir.path(),
            serde_json::json!({"op":"owner_prompts","run_id":"run-a"}),
        );
        assert_eq!(after["owner_prompts"][0]["revision"], 1, "{after}");
        assert_eq!(states(dir.path()), ["req-1:queued", "req-2:queued"]);
        write_panes("idle");
        wait_for(dir.path(), &["req-1:submitted", "req-2:queued"]);
        let sent = std::fs::read_to_string(&log).unwrap();
        let prompts: Vec<_> = sent
            .lines()
            .filter(|l| l.contains("agent prompt"))
            .collect();
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert!(prompts[0].contains("EDITED_TEXT") && !sent.contains("first prompt"));
        // Once sent, the prompt can no longer be edited.
        let late = op(
            dir.path(),
            serde_json::json!({"op":"edit_owner_prompt","run_id":"run-a","request_id":"req-1","content":"too late"}),
        );
        assert_eq!(late["ok"], false, "{late}");
        let ledger = std::fs::read_to_string(ledger_file(dir.path())).unwrap();
        assert!(!ledger.contains("EDITED_TEXT"), "{ledger}");
    }

    #[test]
    fn the_owner_prompt_routes_need_login_and_cannot_name_an_origin() {
        let dir = tempfile::tempdir().unwrap();
        let panes = dir.path().join("panes.json");
        std::fs::write(
            &panes,
            serde_json::json!({"panes":[{"pane_id":"w1:p1","terminal_id":"term_a","agent":"claude","agent_session":"sess-1","agent_status":"working"}]}).to_string(),
        )
        .unwrap();
        std::fs::write(
            state_file(dir.path()),
            serde_json::json!({
                "projects":[{"id":"p","name":"P"}],
                "workstreams":[{"id":"w","project_id":"p","name":"W"}],
                "runs":[{"id":"run-a","workstream_id":"w","cli":"claude","cwd":"/tmp","status":"running","detail":"Fixture","herdr_session":"demo","pane_id":"w1:p1","terminal_id":"term_a","agent_session":"sess-1","created_ms":1}]
            })
            .to_string(),
        )
        .unwrap();
        let hub = start_with(
            dir.path(),
            "demo",
            &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
        );
        let host = format!("127.0.0.1:{}", hub.port);
        let path = "/api/runs/run-a/owner-prompts";
        let (status, _, _) = req(hub.port, "GET", path, &host, None, None);
        assert_eq!(status, 401, "owner prompts need the owner session");
        let (status, _, _) = req(
            hub.port,
            "POST",
            path,
            &host,
            None,
            Some(r#"{"request_id":"r1","content":"x"}"#),
        );
        assert_eq!(status, 401);
        let cookie = login(&hub);
        let body = |extra: &str| format!(r#"{{"request_id":"r1","content":"hello"{extra}}}"#);
        // The endpoint takes no origin, so naming one is refused and creates nothing.
        for extra in [
            r#","origin":"agent""#,
            r#","origin":"owner""#,
            r#","state":"delivered""#,
        ] {
            let (status, _, reply) = req(
                hub.port,
                "POST",
                path,
                &host,
                Some(&cookie),
                Some(&body(extra)),
            );
            assert!((400..500).contains(&status), "{status} {reply}");
        }
        let (_, _, listed) = req(hub.port, "GET", path, &host, Some(&cookie), None);
        assert_eq!(
            json(&listed)["owner_prompts"].as_array().unwrap().len(),
            0,
            "{listed}"
        );
        let (status, _, reply) = req(
            hub.port,
            "POST",
            path,
            &host,
            Some(&cookie),
            Some(&body("")),
        );
        assert_eq!(status, 200, "{reply}");
        let record = &json(&reply)["owner_prompts"][0];
        assert_eq!(
            (record["origin"].as_str(), record["state"].as_str()),
            (Some("owner"), Some("queued"))
        );
        assert_eq!(json(&reply)["send"]["enabled"], true);
        // A repeated request ID returns the existing record.
        let (status, _, again) = req(
            hub.port,
            "POST",
            path,
            &host,
            Some(&cookie),
            Some(&body("")),
        );
        assert_eq!(status, 200);
        assert_eq!(json(&again)["owner_prompts"].as_array().unwrap().len(), 1);
        let (status, _, _) = req(
            hub.port,
            "POST",
            path,
            &host,
            Some(&cookie),
            Some(r#"{"request_id":"r1","content":"different"}"#),
        );
        assert!((400..500).contains(&status));
        // The summary list carries no bodies; run detail does.
        let (_, _, summaries) = req(
            hub.port,
            "GET",
            "/api/run-summaries/v1",
            &host,
            Some(&cookie),
            None,
        );
        assert!(!summaries.contains("hello"), "{summaries}");
        let (_, _, detail) = req(
            hub.port,
            "GET",
            "/api/runs/run-a/detail/v1",
            &host,
            Some(&cookie),
            None,
        );
        assert_eq!(
            json(&detail)["run"]["owner_prompts"][0]["content"],
            "hello",
            "{detail}"
        );
        let drop = format!("{path}/r1/drop");
        let (status, _, _) = req(
            hub.port,
            "POST",
            &drop,
            &host,
            Some(&cookie),
            Some(r#"{"origin":"agent"}"#),
        );
        assert!((400..500).contains(&status));
        let (status, _, reply) = req(hub.port, "POST", &drop, &host, Some(&cookie), Some("{}"));
        assert_eq!(status, 200, "{reply}");
        assert_eq!(json(&reply)["owner_prompts"][0]["state"], "dropped");
        // Edit: login required, unknown fields refused, success, and a refused state.
        let edit_path = |id: &str| format!("{path}/{id}/edit");
        let (_, _, _) = req(
            hub.port,
            "POST",
            path,
            &host,
            Some(&cookie),
            Some(r#"{"request_id":"r2","content":"before"}"#),
        );
        let edit = edit_path("r2");
        let (status, _, _) = req(
            hub.port,
            "POST",
            &edit,
            &host,
            None,
            Some(r#"{"content":"after"}"#),
        );
        assert_eq!(status, 401, "edit needs the owner session");
        for extra in [
            r#","origin":"agent""#,
            r#","state":"delivered""#,
            r#","request_id":"x""#,
        ] {
            let (status, _, _) = req(
                hub.port,
                "POST",
                &edit,
                &host,
                Some(&cookie),
                Some(&format!(r#"{{"content":"after"{extra}}}"#)),
            );
            assert!((400..500).contains(&status), "{extra}");
        }
        let (_, _, unchanged) = req(hub.port, "GET", path, &host, Some(&cookie), None);
        assert_eq!(json(&unchanged)["owner_prompts"][1]["content"], "before");
        let (status, _, reply) = req(
            hub.port,
            "POST",
            &edit,
            &host,
            Some(&cookie),
            Some(r#"{"content":"after"}"#),
        );
        assert_eq!(status, 200, "{reply}");
        assert_eq!(json(&reply)["owner_prompts"][1]["content"], "after");
        assert_eq!(json(&reply)["owner_prompts"][1]["revision"], 1);
        // A dropped prompt is a refused state.
        let (status, _, reply) = req(
            hub.port,
            "POST",
            &edit_path("r1"),
            &host,
            Some(&cookie),
            Some(r#"{"content":"too late"}"#),
        );
        assert!((400..500).contains(&status), "{reply}");
        assert!(reply.contains("dropped"), "{reply}");
    }
}

// ---- Hub log: privacy and failure isolation ----

/// Every line of `hub.log`, which the hub writes into its state directory.
fn hub_log(dir: &std::path::Path) -> String {
    std::fs::read_to_string(dir.join("state/hub.log")).unwrap_or_default()
}

#[test]
fn the_hub_log_never_holds_question_answer_prompt_or_token_text() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    // A GitHub watch whose provider answers with a hostile body: its health
    // transition is logged and the body must not be.
    const PROVIDER: &str = "PRIVATE-PROVIDER-osprey-6613";
    let (github, mode, stop) = crate::github::github_health_fixture();
    *mode.lock().unwrap() = crate::github::github_response(
        "429 Too Many Requests",
        "X-RateLimit-Reset: {RESET}\r\n",
        &format!(r#"{{"message":"{PROVIDER}"}}"#),
    );
    let mut store = open_store(dir.path());
    let project = store.create_project("GH").unwrap();
    drop(store);
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("DROVER_GITHUB_API_BASE", &github),
            ("DROVER_GITHUB_MIN_REFRESH_MS", "0"),
        ],
    );
    let cookie = login(&h);
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/projects/{}/github/watches", project.id),
            r#"{"repository":"https://github.com/example/repo","owner_login":"owner","enabled":true}"#
        )
        .0,
        200
    );
    poll_until_every(
        "the watch to report health",
        Duration::from_secs(15),
        Duration::from_millis(100),
        || {
            let health = get(&h, &cookie, "/api/artifacts")["artifact_data"]["watches"][0]
                ["health_code"]
                .clone();
            if health.is_null() {
                Err(health)
            } else {
                Ok(())
            }
        },
    );
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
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
    const QUESTION: &str = "PRIVATE-QUESTION-zebra-4471";
    const ANSWER: &str = "PRIVATE-ANSWER-walrus-9082";
    const PROMPT: &str = "PRIVATE-PROMPT-heron-5530";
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
    // An owner prompt through the hub (accepted or refused, its text reached the hub).
    post(
        &h,
        &cookie,
        &format!("/api/runs/{run_id}/owner-prompts"),
        &serde_json::json!({"request_id":"log-privacy-1","content":PROMPT}).to_string(),
    );
    let token = std::fs::read_to_string(dir.path().join("state/auth-token"))
        .unwrap()
        .trim()
        .to_string();
    assert!(!token.is_empty());
    let text = hub_log(dir.path());
    assert!(
        text.contains("\"event\":\"hub_start\""),
        "the log must exist for this test to mean anything: {text:?}"
    );
    assert!(
        text.contains("\"event\":\"github_watch_health\""),
        "the watch health transition must be logged for this test to bite: {text:?}"
    );
    for event in ["run_launched", "run_status"] {
        assert!(
            text.lines()
                .any(|line| line.contains(event) && line.contains(&run_id)),
            "{event} must be logged for this test to bite: {text:?}"
        );
    }
    for needle in [
        PROVIDER,
        "osprey",
        QUESTION,
        ANSWER,
        PROMPT,
        token.as_str(),
        cookie.as_str(),
        "zebra",
        "walrus",
        "heron",
    ] {
        assert!(
            !text.contains(needle),
            "{needle} reached the hub log: {text}"
        );
    }
    // Every line is one JSON object with the fixed shape.
    for line in text.lines() {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(value["ts"].is_u64() && value["level"].is_string() && value["event"].is_string());
    }
}

#[test]
fn an_unwritable_hub_log_never_stops_the_hub_and_doctor_says_so() {
    let dir = tempfile::tempdir().unwrap();
    // A directory where the log belongs: every append fails.
    std::fs::create_dir_all(dir.path().join("state/hub.log")).unwrap();
    let h = start_with(dir.path(), "demo", &[]);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        v["run"]["status"], "running",
        "the hub serves normally: {v}"
    );
    let checks = doctor_output(&["--state-dir", dir.path().to_str().unwrap()]);
    let check = diagnostic(&checks, "hub log");
    assert_eq!(check["outcome"], "warn", "{check}");
    assert!(
        check["detail"].as_str().unwrap().contains("not writable"),
        "{check}"
    );
}
