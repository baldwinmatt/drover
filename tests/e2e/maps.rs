use crate::common::*;
use crate::remote::{cut_relays, launched_snapshot, remote, start_remote_hub, wait_host};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

// Synthetic Markdown sources only: these tests never touch the project's tracker.
fn planning_fixture(root: &std::path::Path) {
    std::fs::create_dir_all(root.join("issues")).unwrap();
    std::fs::write(
        root.join("map.md"),
        "# Synthetic map\n\n## Decisions so far\n",
    )
    .unwrap();
    for (n, status, extra) in [
        (1, "open", ""),
        (2, "open", ""),
        (3, "open", "Blocked by: 1\n"),
        (4, "claimed", ""),
        (5, "open", "Owner decision: yes\n"),
    ] {
        std::fs::write(root.join(format!("issues/{n:02}-ticket.md")),format!("# Synthetic ticket {n}\nType: build\nStatus: {status}\n{extra}\n## Demo\nSynthetic work only.\n")).unwrap();
    }
}

fn planning_project(h: &Hub, cookie: &str, root: &std::path::Path, host: &str) -> (String, String) {
    let (_, p) = post(h, cookie, "/api/projects", r#"{"name":"Planning fixture"}"#);
    let p = p["project"]["id"].as_str().unwrap().to_owned();
    let (_, w) = post(
        h,
        cookie,
        &format!("/api/projects/{p}/workstreams"),
        r#"{"name":"Source work"}"#,
    );
    let w = w["workstream"]["id"].as_str().unwrap().to_owned();
    let (status, v) = post(
        h,
        cookie,
        &format!("/api/projects/{p}/execution"),
        &serde_json::json!({"default_host":host,"checkouts":{host:root}}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    (p, w)
}

fn register_synthetic_map(h: &Hub, cookie: &str, p: &str, w: &str, host: &str) -> String {
    let (status, v) = post(
        h,
        cookie,
        &format!("/api/projects/{p}/maps"),
        &serde_json::json!({"host":host,"path":"map.md","workstream_id":w}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    assert!(v["map"]["unavailable"].is_null(), "{v}");
    v["map"]["id"].as_str().unwrap().to_owned()
}

fn map_preview(h: &Hub, cookie: &str, map: &str, ticket: u32) -> serde_json::Value {
    let (status, v) = post(
        h,
        cookie,
        "/api/source-launches/preview",
        &serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":ticket},"options":{}})
            .to_string(),
    );
    assert_eq!(status, 200, "{v}");
    v["source_preview"].clone()
}

// Exercise the installed command, not a generated prompt or an alternate claim API.
// Raw mode is deliberately available for policy/read-only assertions below.
fn wayfinder_command_raw(
    state: &std::path::Path,
    map: &str,
    ticket: u32,
    request: &str,
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_drover"))
        .arg("wayfinder")
        .arg("--state-dir")
        .arg(state)
        .arg("--request-id")
        .arg(request)
        .arg("--")
        .arg(map)
        .arg(ticket.to_string())
        .output()
        .unwrap()
}

fn owner_command_json(output: &std::process::Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "missing single command JSON document: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn launch_confirmation_command(
    state: &std::path::Path,
    id: &str,
    launch_anyway: bool,
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
    command
        .arg("launch-confirmation")
        .arg(id)
        .arg("--state-dir")
        .arg(state);
    if launch_anyway {
        command.arg("--launch-anyway");
    }
    command.output().unwrap()
}

fn wayfinder_command(
    state: &std::path::Path,
    map: &str,
    ticket: u32,
    request: &str,
) -> (bool, serde_json::Value) {
    let output = wayfinder_command_raw(state, map, ticket, request);
    let value = owner_command_json(&output);
    // Existing positive scenarios explicitly consent to only the opaque result
    // of their original immutable Wayfinder request. Never resend Wayfinder or
    // reconstruct its source payload in order to obtain a launch.
    if !output.status.success()
        && matches!(
            value["authentication"]["status"].as_str(),
            Some("signed_in" | "unable_to_determine")
        )
    {
        if let Some(id) = value["confirmation_id"].as_str() {
            let reviewed = launch_confirmation_command(state, id, false);
            let review = owner_command_json(&reviewed);
            assert!(reviewed.status.success(), "{review}");
            assert_eq!(review["pending"], true);
            assert_eq!(review["confirmation_id"], id);
            let confirmed = launch_confirmation_command(state, id, true);
            let result = owner_command_json(&confirmed);
            return (confirmed.status.success(), result);
        }
    }
    (output.status.success(), value)
}

#[test]
fn wayfinder_authentication_preview_and_read_only_confirmation_never_claim_or_launch() {
    let checkout = tempfile::tempdir().unwrap();
    planning_fixture(checkout.path());
    let state = tempfile::tempdir().unwrap();
    let log = state.path().join("calls");
    let ticket = checkout.path().join("issues/01-ticket.md");
    let original = std::fs::read(&ticket).unwrap();
    let h = start_with(
        state.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_CLAIM_CHECK", ticket.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (p, w) = planning_project(&h, &cookie, checkout.path(), "local");
    let map = register_synthetic_map(&h, &cookie, &p, &w, "local");
    // First prove the owner CLI cannot turn a definitive negative into an
    // opaque confirmation or source claim. These are strict owned fixtures.
    let executable = h._authentication.path().join("claude");
    let normal = std::fs::read_to_string(&executable).unwrap();
    let signed_out = normal.replace(
        r#"claude:auth:status:2) printf '%s\n' '{"loggedIn":true,"authMethod":"claude.ai"}'; exit 0;;"#,
        r#"claude:auth:status:2) printf '%s\n' '{"loggedIn":false,"authMethod":"none"}'; exit 1;;"#,
    );
    assert_ne!(signed_out, normal);
    std::fs::write(&executable, signed_out).unwrap();
    let blocked = wayfinder_command_raw(state.path(), &map, 1, "command-signed-out");
    let refusal = owner_command_json(&blocked);
    assert!(!blocked.status.success(), "{refusal}");
    assert_eq!(refusal["authentication"]["status"], "signed_out");
    assert!(refusal["confirmation_id"].is_null());
    assert!(!String::from_utf8_lossy(&blocked.stderr).contains("--launch-anyway"));
    assert_eq!(std::fs::read(&ticket).unwrap(), original);
    assert!(get(&h, &cookie, "/api/run-summaries/v1")["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(count(&log, "tab create"), 0);
    assert_eq!(count(&log, "agent start"), 0);
    // An unreadable status keeps the explicit-consent demo (a signed-in CLI
    // launches without it); this image edit is not the post-login Re-check scenario.
    std::fs::write(&executable, inconclusive_claude_status(&normal)).unwrap();
    let raw = wayfinder_command_raw(state.path(), &map, 1, "command-review-only");
    let challenge = owner_command_json(&raw);
    assert!(
        !raw.status.success(),
        "fresh command must wait for explicit owner consent: {challenge}"
    );
    assert_eq!(challenge["authentication"]["status"], "unable_to_determine");
    assert_eq!(challenge["preview"]["workstream_id"], w);
    assert_eq!(challenge["preview"]["host"], "local");
    assert!(String::from_utf8_lossy(&raw.stderr).contains("launch-confirmation"));
    let id = challenge["confirmation_id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    let read = launch_confirmation_command(state.path(), id, false);
    let pending = owner_command_json(&read);
    assert!(read.status.success(), "{pending}");
    assert_eq!(pending["pending"], true);
    assert_eq!(pending["confirmation_id"], id);
    let human = String::from_utf8_lossy(&read.stderr);
    assert!(
        human.contains("Workstream:")
            && human.contains(&w)
            && human.contains("Host: local")
            && human.contains("Exact initial task:")
    );
    assert!(human.contains(challenge["preview"]["final_prompt"].as_str().unwrap()));
    assert_eq!(
        std::fs::read(&ticket).unwrap(),
        original,
        "preview/read-only confirmation wrote the source claim"
    );
    assert!(!ticket.with_extension("md.observed").exists());
    assert!(get(&h, &cookie, "/api/run-summaries/v1")["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(count(&log, "tab create"), 0);
    assert_eq!(count(&log, "agent start"), 0);
    let admitted = launch_confirmation_command(state.path(), id, true);
    let result = owner_command_json(&admitted);
    assert!(admitted.status.success(), "{result}");
    let run = result["run"]["id"].as_str().unwrap();
    assert_eq!(result["run"]["source_request_id"], "command-review-only");
    wait_until("explicit command consent creates one tab", || {
        count(&log, "tab create") == 1
    });
    assert!(std::fs::read_to_string(&ticket)
        .unwrap()
        .contains("Drover claim: command-review-only"));
    let receipt = launch_confirmation_command(state.path(), id, false);
    assert!(receipt.status.success());
    assert_eq!(owner_command_json(&receipt)["run"]["id"], run);
    let replay = wayfinder_command_raw(state.path(), &map, 1, "command-review-only");
    assert!(replay.status.success());
    assert_eq!(owner_command_json(&replay)["run"]["id"], run);
    assert_eq!(
        get(&h, &cookie, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(count(&log, "tab create"), 1);
}

#[test]
fn owner_decision_ticket_dispatches_and_keeps_its_decision_item() {
    // Synthetic Markdown and a fake Herdr: no live agent or owner state.
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let log = state.path().join("calls");
    let panes = state.path().join("panes.json");
    std::fs::write(&panes,r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"owner-session","agent_status":"idle"}]}"#).unwrap();
    let h = start_with(
        state.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (p, w) = planning_project(&h, &cookie, root.path(), "local");
    let map = register_synthetic_map(&h, &cookie, &p, &w, "local");
    let ticket = |v: &serde_json::Value| {
        let found = v["planning"]["maps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == map.as_str())
            .unwrap()["snapshot"]["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["number"] == 5)
            .unwrap()
            .clone();
        found
    };
    let before = ticket(&get(&h, &cookie, "/api/planning"));
    assert!(before["decision_since_ms"].as_u64().is_some(), "{before}");
    let preview = map_preview(&h, &cookie, &map, 5);
    assert!(
        preview["settings"]["final_prompt"]
            .as_str()
            .unwrap()
            .contains("This ticket is an owner decision"),
        "{preview}"
    );
    let (ok, reply) = wayfinder_command(state.path(), &map, 5, "owner-decision-run");
    assert!(ok, "{reply}");
    let id = reply["run"]["id"].as_str().unwrap().to_owned();
    wait_until("owner-decision run running", || {
        run_view(&h, &cookie, &id)["status"] == "running"
    });
    let after = ticket(&get(&h, &cookie, "/api/planning"));
    assert_eq!(after["status"], "claimed", "{after}");
    assert_eq!(after["decision_since_ms"], before["decision_since_ms"]);
}

#[test]
fn wayfinder_command_dispatches_once_and_routes_questions_to_that_run() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    std::fs::write(
        root.path().join("issues/06-resolved.md"),
        "# Completed fixture\nType: task\nStatus: resolved\n",
    )
    .unwrap();
    let state = tempfile::tempdir().unwrap();
    let claim = root.path().join("issues/01-ticket.md");
    let log = state.path().join("calls");
    let panes = state.path().join("panes.json");
    std::fs::write(&panes,r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"command-session","agent_status":"idle"}]}"#).unwrap();
    let h = start_with(
        state.path(),
        "demo",
        &[
            ("FAKE_HERDR_CLAIM_CHECK", claim.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (p, w) = planning_project(&h, &cookie, root.path(), "local");
    let map = register_synthetic_map(&h, &cookie, &p, &w, "local");
    for ticket in [3, 4, 6, 99] {
        let (ok, reply) =
            wayfinder_command(state.path(), &map, ticket, &format!("refuse-{ticket}"));
        assert!(!ok, "{reply}");
        assert_eq!(
            get(&h, &cookie, "/api/run-summaries/v1")["runs"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }
    // Two owner requests race for one authoritative claim; one command wins.
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| wayfinder_command(state.path(), &map, 1, "command-first"));
        let second = scope.spawn(|| wayfinder_command(state.path(), &map, 1, "command-second"));
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|r| r.0).count(), 1, "{results:?}");
    let run = &results.iter().find(|r| r.0).unwrap().1["run"];
    let id = run["id"].as_str().unwrap();
    let request = run["source_request_id"].as_str().unwrap();
    wait_until("command run running", || {
        run_view(&h, &cookie, id)["status"] == "running"
    });
    assert!(claim.with_extension("md.observed").exists());
    let (ok, replay) = wayfinder_command(state.path(), &map, 1, request);
    assert!(ok, "{replay}");
    assert_eq!(replay["run"]["id"], id);
    assert!(!wayfinder_command(state.path(), &map, 2, request).0);
    wait_until("command worker initial task", || {
        run_view(&h, &cookie, id)["launch_prompt_outcome"] == "submitted"
    });
    let prompt_log = std::fs::read_to_string(&log).unwrap();
    assert!(prompt_log.contains(run["launch"]["final_prompt"].as_str().unwrap()));
    assert!(
        !prompt_log.contains("dispatched-worker context"),
        "task must not gain a hidden prefix"
    );
    let mut mcp = McpClient::from_config(
        state
            .path()
            .join(format!("state/mcp/{id}.json"))
            .to_str()
            .unwrap(),
    );
    assert_eq!(
        mcp.worker_context(),
        serde_json::json!({"run_id":id,"claim_id":request,"map_id":map,"ticket":1})
    );
    assert!(
        !mcp.tool(
            "drover_report_status",
            serde_json::json!({"message":"Synthetic command worker"})
        )
        .0
    );
    assert_eq!(
        run_view(&h, &cookie, id)["reported_status"],
        "Synthetic command worker"
    );
    let call = mcp.tool_send(
        "drover_ask_question",
        serde_json::json!({"question":"Choose synthetic direction","choices":["alpha","beta"]}),
    );
    let question = wait_for_question(&h, &cookie);
    assert_eq!(question["run_id"], id);
    let qid = question["id"].as_str().unwrap();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/questions/{qid}/answer"),
            r#"{"answer":"alpha"}"#
        )
        .0,
        200
    );
    let answer = mcp.recv();
    assert_eq!(answer["id"], call);
    assert!(answer.to_string().contains("alpha"));
    assert_eq!(
        get(&h, &cookie, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(log)
            .unwrap()
            .matches("tab create")
            .count(),
        1
    );
}

#[test]
fn wayfinder_command_failure_unknown_and_ambiguous_sources_keep_existing_guards() {
    for unknown in [false, true] {
        let outer = tempfile::tempdir().unwrap();
        let root = outer
            .path()
            .join(if unknown { "checkout" } else { "no-tab" });
        planning_fixture(&root);
        let state = tempfile::tempdir().unwrap();
        let env = if unknown {
            vec![("FAKE_HERDR_NOT_READY", "1")]
        } else {
            vec![]
        };
        let h = start_with(state.path(), "demo", &env);
        let c = login(&h);
        let (p, w) = planning_project(&h, &c, &root, "local");
        let map = register_synthetic_map(&h, &c, &p, &w, "local");
        let (ok, reply) = wayfinder_command(state.path(), &map, 1, "command-outcome");
        assert!(ok, "{reply}");
        let id = reply["run"]["id"].as_str().unwrap();
        wait_until("command launch outcome", || {
            run_view(&h, &c, id)["status"] == if unknown { "unknown" } else { "failed" }
        });
        wait_until("command claim outcome", || {
            std::fs::read_to_string(root.join("issues/01-ticket.md"))
                .unwrap()
                .contains(if unknown {
                    "Status: claimed"
                } else {
                    "Status: open"
                })
        });
        let (ok, replay) = wayfinder_command(state.path(), &map, 1, "command-outcome");
        assert!(ok, "{replay}");
        assert_eq!(replay["run"]["id"], id);
        assert!(std::fs::read_to_string(root.join("issues/04-ticket.md"))
            .unwrap()
            .contains("Status: claimed"));
        let other = outer.path().join("other");
        planning_fixture(&other);
        let (p2, w2) = planning_project(&h, &c, &other, "local");
        register_synthetic_map(&h, &c, &p2, &w2, "local");
        for ambiguous in ["map.md", "Synthetic map"] {
            let (ok, reply) = wayfinder_command(state.path(), ambiguous, 2, "ambiguous-command");
            assert!(!ok, "{reply}");
            assert!(
                reply.to_string().contains("ambiguous map identity"),
                "{reply}"
            );
        }
        assert!(!wayfinder_command(state.path(), "unregistered", 2, "missing-command").0);
        assert_eq!(
            get(&h, &c, "/api/run-summaries/v1")["runs"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
}

#[test]
fn a_held_remote_claim_does_not_block_local_confirmation_or_get_recovered_as_abandoned() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("local");
    let remote = dir.path().join("remote");
    planning_fixture(&local);
    planning_fixture(&remote);
    let hold = dir.path().join("claim-hold");
    std::fs::write(&hold, "").unwrap();
    let spoke = start_spoke(&dir.path().join("spoke"), &[]);
    let h = start_remote_hub(
        &dir.path().join("hub"),
        &spoke,
        &[("FAKE_SSH_CLAIM_HOLD", hold.to_str().unwrap())],
    );
    let cookie = login(&h);
    wait_host(&h, &cookie, "connected", |host| {
        host["state"] == "connected"
    });
    let (lp, lw) = planning_project(&h, &cookie, &local, "local");
    let (rp, rw) = planning_project(&h, &cookie, &remote, "linux");
    let lm = register_synthetic_map(&h, &cookie, &lp, &lw, "local");
    let rm = register_synthetic_map(&h, &cookie, &rp, &rw, "linux");
    let local_preview = map_preview(&h, &cookie, &lm, 1);
    let remote_preview = map_preview(&h, &cookie, &rm, 1);
    std::thread::scope(|scope| {
        let request =
            serde_json::json!({"request_id":"held-remote-host","expected":remote_preview})
                .to_string();
        let hub_ref = &h;
        let cookie_ref = &cookie;
        let slow = scope.spawn(move || post(hub_ref, cookie_ref, "/api/source-launches", &request));
        wait_until("remote claim reached its hold", || {
            hold.with_extension("observed").exists()
                || std::path::PathBuf::from(format!("{}.observed", hold.display())).exists()
        });
        let held_since = Instant::now();
        let fast = post(
            &h,
            &cookie,
            "/api/source-launches",
            &serde_json::json!({"request_id":"independent-local-host","expected":local_preview})
                .to_string(),
        );
        // Had it waited behind the remote claim, only the relay giving up on
        // the hold could have let it through.
        let blocked = std::path::PathBuf::from(format!("{}.expired", hold.display())).exists();
        // Long enough for a recovery sweep to see the held intent.
        std::thread::sleep(Duration::from_millis(5500).saturating_sub(held_since.elapsed()));
        let runs = get(&h, &cookie, "/api/run-summaries/v1");
        let active = runs["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["source_request_id"] == "held-remote-host")
            .unwrap()
            .clone();
        std::fs::remove_file(&hold).unwrap();
        let slow = slow.join().unwrap();
        assert!(!blocked, "remote claim blocked local confirmation");
        assert_eq!(fast.0, 200, "{}", fast.1);
        assert_eq!(slow.0, 200, "{}", slow.1);
        assert_eq!(
            active["source_stage"], "preparing",
            "active remote intent was recovered as abandoned: {active}"
        );
        assert_ne!(active["status"], "failed");
    });
}

#[test]
fn map_claim_precedes_launch_and_confirmations_replay_without_a_second_run() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let claim = root.path().join("issues/01-ticket.md");
    let log = state.path().join("calls");
    let panes = state.path().join("panes.json");
    write_pane_snapshot(&panes,r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"source-session","agent_status":"idle"}]}"#).unwrap();
    let h = start_with(
        state.path(),
        "demo",
        &[
            ("FAKE_HERDR_CLAIM_CHECK", claim.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (p, w) = planning_project(&h, &cookie, root.path(), "local");
    let map = register_synthetic_map(&h, &cookie, &p, &w, "local");
    let expected = map_preview(&h, &cookie, &map, 1);
    let body = serde_json::json!({"request_id":"map-confirmation","expected":expected}).to_string();
    let (status, v) = post(&h, &cookie, "/api/source-launches", &body);
    assert_eq!(status, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_owned();
    wait_until("source launch", || {
        run_view(&h, &cookie, &id)["status"] == "running"
    });
    assert!(claim.with_extension("md.observed").exists());
    assert!(std::fs::read_to_string(&claim)
        .unwrap()
        .contains("Drover claim: map-confirmation"));
    let (_, duplicate) = post(&h, &cookie, "/api/source-launches", &body);
    assert_eq!(duplicate["run"]["id"], id);
    wait_until("seed prompt", || {
        std::fs::read_to_string(&log)
            .unwrap()
            .contains("Invoke the Wayfinder skill")
    });
    let calls = std::fs::read_to_string(&log).unwrap();
    assert_eq!(calls.matches("tab create").count(), 1);
    assert!(calls.contains("exact ticket 01") && calls.contains("drover_ask_question"));
    assert_eq!(
        get(&h, &cookie, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/source-launches/preview",
            &serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":4},"options":{}})
                .to_string()
        )
        .0,
        400
    );
    let expected = map_preview(&h, &cookie, &map, 2);
    std::fs::write(
        root.path().join("issues/02-ticket.md"),
        "# External claim\nType: build\nStatus: claimed\n",
    )
    .unwrap();
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/source-launches",
            &serde_json::json!({"request_id":"stale","expected":expected}).to_string()
        )
        .0,
        400
    );
    assert_eq!(
        get(&h, &cookie, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    std::fs::remove_file(root.path().join("map.md")).unwrap();
    let (_, v) = post(&h, &cookie, &format!("/api/maps/{map}/refresh"), "{}");
    assert!(v["map"]["unavailable"].is_string());
    assert_eq!(v["map"]["snapshot"]["title"], "Synthetic map");
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/source-launches/preview",
            &serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":2},"options":{}})
                .to_string()
        )
        .0,
        400
    );
}

#[test]
fn map_definite_nonlaunch_releases_own_claim_but_unknown_launch_keeps_it() {
    for unknown in [false, true] {
        let outer = tempfile::tempdir().unwrap();
        let root = outer
            .path()
            .join(if unknown { "checkout" } else { "no-tab" });
        planning_fixture(&root);
        let state = tempfile::tempdir().unwrap();
        let env = if unknown {
            vec![("FAKE_HERDR_NOT_READY", "1")]
        } else {
            vec![]
        };
        let h = start_with(state.path(), "demo", &env);
        let c = login(&h);
        let (p, w) = planning_project(&h, &c, &root, "local");
        let map = register_synthetic_map(&h, &c, &p, &w, "local");
        let expected = map_preview(&h, &c, &map, 1);
        let (_, v) = post(
            &h,
            &c,
            "/api/source-launches",
            &serde_json::json!({"request_id":"failure-claim","expected":expected}).to_string(),
        );
        let id = v["run"]["id"].as_str().unwrap();
        wait_until("final launch outcome", || {
            run_view(&h, &c, id)["status"] == if unknown { "unknown" } else { "failed" }
        });
        if unknown {
            let deadline = Instant::now() + Duration::from_secs(6);
            loop {
                assert!(
                    std::fs::read_to_string(root.join("issues/01-ticket.md"))
                        .unwrap()
                        .contains("Status: claimed"),
                    "unknown launch claim released during a later sweep"
                );
                assert_eq!(run_view(&h, &c, id)["status"], "unknown");
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        } else {
            wait_until("matching claim released", || {
                std::fs::read_to_string(root.join("issues/01-ticket.md"))
                    .unwrap()
                    .contains("Status: open")
            });
        }
        assert!(std::fs::read_to_string(root.join("issues/04-ticket.md"))
            .unwrap()
            .contains("Status: claimed"));
    }
}

#[test]
fn document_sources_are_attachment_bound_and_preflight_access_before_launch() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("document.md");
    std::fs::write(
        &file,
        "# Proposal\nUse blue.\n\n## Open comments\nOwner: use green instead.\n",
    )
    .unwrap();
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let (status,_)=post(&h,&c,"/api/artifacts/attach",&serde_json::json!({"scope":{"kind":"workstream","id":w},"reference":{"kind":"file","host":"local","path":file},"group":"doc","title":"Proposal"}).to_string());
    assert_eq!(status, 200);
    let data = get(&h, &c, "/api/artifacts");
    let a = &data["artifact_data"]["attachments"][0];
    let attachment = a["id"].as_str().unwrap();
    let request = serde_json::json!({"kind":"document","attachment_id":attachment});
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/preview",
        &serde_json::json!({"request":request,"options":{}}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    let expected = v["source_preview"].clone();
    assert!(expected["settings"]["final_prompt"]
        .as_str()
        .unwrap()
        .contains("open threads"));
    assert_eq!(expected["settings"]["workstream_id"], w);
    post(
        &h,
        &c,
        &format!("/api/attachments/{attachment}/detach"),
        &serde_json::json!({"revision":a["revision"]}).to_string(),
    );
    assert_eq!(
        post(
            &h,
            &c,
            "/api/source-launches",
            &serde_json::json!({"request_id":"detached","expected":expected}).to_string()
        )
        .0,
        400
    );
    let (_,artifact)=post(&h,&c,"/api/artifacts/attach",&serde_json::json!({"scope":{"kind":"project","id":p},"reference":{"kind":"file","host":"local","path":file},"group":"doc"}).to_string());
    assert!(artifact["ok"].as_bool().unwrap());
    let data = get(&h, &c, "/api/artifacts");
    let a = data["artifact_data"]["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["scope"]["kind"] == "project")
        .unwrap();
    std::fs::remove_file(&file).unwrap();
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/preview",
        &serde_json::json!({"request":{"kind":"document","attachment_id":a["id"]},"options":{}})
            .to_string(),
    );
    assert_eq!(status, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("missing"));
    assert!(get(&h, &c, "/api/run-summaries/v1")["runs"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn remote_map_operations_claim_only_the_authoritative_spoke_checkout() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let spoke_dir = tempfile::tempdir().unwrap();
    let claim = root.path().join("issues/01-ticket.md");
    let spoke = start_spoke(
        spoke_dir.path(),
        &[("FAKE_HERDR_CLAIM_CHECK", claim.to_str().unwrap())],
    );
    let log = state.path().join("source-actions");
    let h = start_remote_hub(
        state.path(),
        &spoke,
        &[("FAKE_SSH_SOURCE_LOG", log.to_str().unwrap())],
    );
    let c = login(&h);
    wait_host(&h, &c, "spoke connected", |v| v["state"] == "connected");
    let (p, w) = planning_project(&h, &c, root.path(), "linux");
    let map = register_synthetic_map(&h, &c, &p, &w, "linux");
    let expected = map_preview(&h, &c, &map, 1);
    assert_eq!(expected["settings"]["host"], "linux");
    assert!(expected["execution_spoke_id"].is_string());
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches",
        &serde_json::json!({"request_id":"remote-map","expected":expected}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    assert!(std::fs::read_to_string(claim)
        .unwrap()
        .contains("Drover claim: remote-map"));
    let id = v["run"]["id"].as_str().unwrap();
    let config = spoke_dir.path().join(format!("mcp/{id}.json"));
    wait_until("remote generated worker MCP config", || {
        mcp_config_ready(&config)
    });
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    assert_eq!(
        mcp.worker_context(),
        serde_json::json!({"run_id":id,"claim_id":"remote-map","map_id":map,"ticket":1})
    );
    let actions = std::fs::read_to_string(log).unwrap_or_default();
    assert!(
        actions.lines().any(|action| action == "read_map"),
        "read_map did not cross the spoke relay: {actions}"
    );
    assert!(
        actions.lines().any(|action| action == "claim"),
        "claim did not cross the spoke relay: {actions}"
    );
}

#[test]
fn map_lost_remote_launch_ack_retains_claim_and_never_duplicates_after_restart() {
    let mut r = remote(&[("FAKE_HERDR_TAB_DELAY", "3")]);
    wait_host(&r.hub, &r.cookie, "remote map host", |v| {
        v["state"] == "connected"
    });
    let checkout = r._dir.path().join("map-checkout");
    planning_fixture(&checkout);
    let (p, w) = planning_project(&r.hub, &r.cookie, &checkout, "linux");
    let map = register_synthetic_map(&r.hub, &r.cookie, &p, &w, "linux");
    let expected = map_preview(&r.hub, &r.cookie, &map, 1);
    let body = serde_json::json!({"request_id":"lost-map-reply","expected":expected}).to_string();
    let (status, v) = post(&r.hub, &r.cookie, "/api/source-launches", &body);
    assert_eq!(status, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_owned();
    wait_until("map's first tab operation", || {
        count(&r.spoke_log, "tab create") == 1
    });
    assert!(
        std::fs::read_to_string(checkout.join("issues/01-ticket.md"))
            .unwrap()
            .contains("Drover claim: lost-map-reply")
    );
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_until("uncertain map launch", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "unknown"
    });
    let (_, retry) = post(&r.hub, &r.cookie, "/api/source-launches", &body);
    assert_eq!(retry["run"]["id"], id);
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();
    r.hub = start_remote_hub(
        &r._dir.path().join("hub"),
        &r.spoke,
        &[
            ("FAKE_SSH_DOWN", r.down.to_str().unwrap()),
            ("FAKE_SSH_PIDFILE", r.pids.to_str().unwrap()),
        ],
    );
    r.cookie = login(&r.hub);
    let (_, retry) = post(&r.hub, &r.cookie, "/api/source-launches", &body);
    assert_eq!(retry["run"]["id"], id);
    assert_eq!(retry["run"]["status"], "unknown");
    std::thread::sleep(Duration::from_millis(3500));
    std::fs::remove_file(&r.down).unwrap();
    wait_host(&r.hub, &r.cookie, "map host reconnect", |v| {
        v["state"] == "connected"
    });
    assert!(
        std::fs::read_to_string(checkout.join("issues/01-ticket.md"))
            .unwrap()
            .contains("Status: claimed")
    );
    assert!(
        std::fs::read_to_string(checkout.join("issues/04-ticket.md"))
            .unwrap()
            .contains("Status: claimed")
    );
    wait_until("completed remote launch reconciliation", || {
        run_view(&r.hub, &r.cookie, &id)["detail"]
            .as_str()
            .unwrap()
            .contains("recorded start and current conversation continuity")
    });
    assert_call_counts_stay(
        &r.spoke_log,
        &[("tab create", 1), ("agent start", 0), ("agent prompt", 0)],
    );
    assert_eq!(count(&r.spoke_log, "tab create"), 1);
    assert_eq!(count(&r.spoke_log, "agent start"), 0);
    assert_eq!(count(&r.spoke_log, "agent prompt"), 0);
}

#[test]
fn a_claim_refused_after_preview_never_starts_an_asynchronous_tab() {
    let dir = tempfile::tempdir().unwrap();
    let checkout = dir.path().join("checkout");
    planning_fixture(&checkout);
    let log = dir.path().join("calls");
    let spoke = start_spoke(
        &dir.path().join("spoke"),
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let held = dir.path().join("claim-held");
    let h = start_remote_hub(
        &dir.path().join("hub"),
        &spoke,
        &[("FAKE_SSH_CLAIM_HOLD", held.to_str().unwrap())],
    );
    let c = login(&h);
    wait_host(&h, &c, "claim host", |v| v["state"] == "connected");
    let (p, w) = planning_project(&h, &c, &checkout, "linux");
    let map = register_synthetic_map(&h, &c, &p, &w, "linux");
    let expected = map_preview(&h, &c, &map, 1);
    std::fs::write(&held, "hold before spoke claim").unwrap();
    std::thread::scope(|scope| {
        let posting = scope.spawn(|| {
            post(
                &h,
                &c,
                "/api/source-launches",
                &serde_json::json!({"request_id":"late-refusal","expected":expected}).to_string(),
            )
        });
        wait_until("claim reaches spoke boundary", || {
            held.with_extension("observed").exists()
                || std::path::PathBuf::from(format!("{}.observed", held.display())).exists()
        });
        let claimed = Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["tracker", "claim", "--checkout"])
            .arg(&checkout)
            .args([
                "--map",
                "map.md",
                "--ticket",
                "1",
                "--token",
                "external-claim",
            ])
            .output()
            .unwrap();
        assert!(
            claimed.status.success(),
            "{}",
            String::from_utf8_lossy(&claimed.stderr)
        );
        std::fs::remove_file(&held).unwrap();
        let (status, reply) = posting.join().unwrap();
        assert_eq!(status, 200, "{reply}");
        assert_eq!(reply["run"]["status"], "failed", "{reply}");
        assert_call_counts_stay(&log, &[("tab create", 0), ("agent start", 0)]);
    });
}

#[test]
fn local_tracker_cli_and_hub_dispatch_use_the_same_atomic_claim() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let log = state.path().join("calls");
    let h = start_with(
        state.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let expected = map_preview(&h, &c, &map, 1);
    let body = serde_json::json!({"request_id":"web-claim","expected":expected}).to_string();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let b = barrier.clone();
    let checkout = root.path().to_path_buf();
    let cli = std::thread::spawn(move || {
        b.wait();
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["tracker", "claim", "--checkout"])
            .arg(checkout)
            .args([
                "--map",
                "map.md",
                "--ticket",
                "1",
                "--token",
                "external-claim",
            ])
            .output()
            .unwrap()
            .status
            .success()
    });
    let b = barrier.clone();
    let port = h.port;
    let cookie = c.clone();
    let web = std::thread::spawn(move || {
        b.wait();
        req(
            port,
            "POST",
            "/api/source-launches",
            &format!("127.0.0.1:{port}"),
            Some(&cookie),
            Some(&body),
        )
        .0
    });
    barrier.wait();
    let cli_won = cli.join().unwrap();
    let status = web.join().unwrap();
    let text = std::fs::read_to_string(root.path().join("issues/01-ticket.md")).unwrap();
    if cli_won {
        assert!(text.contains("Drover claim: external-claim"));
        assert_call_counts_stay(&log, &[("tab create", 0)]);
        assert_eq!(count(&log, "tab create"), 0);
    } else {
        assert!(text.contains("Drover claim: web-claim"));
        assert_eq!(status, 200);
        wait_until("web claim launch", || count(&log, "tab create") == 1);
    }
    assert!(text.contains("Status: claimed"));
}

#[test]
fn committed_claim_without_launch_recovers_after_lost_reply_or_failed_hub_save() {
    for lose_reply in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let spoke = start_spoke(
            &dir.path().join("spoke"),
            &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
        );
        let hub_dir = dir.path().join("hub");
        let trigger = dir.path().join("claim-fault");
        let down = dir.path().join("down");
        let release_hold = dir.path().join("release-reply-hold");
        let env = [
            ("FAKE_SSH_CLAIM_FAULT", trigger.to_str().unwrap()),
            ("FAKE_SSH_DOWN", down.to_str().unwrap()),
            ("FAKE_SSH_RELEASE_HOLD", release_hold.to_str().unwrap()),
        ];
        let mut h = start_remote_hub(&hub_dir, &spoke, &env);
        let mut c = login(&h);
        wait_host(&h, &c, "connected for source", |v| {
            v["state"] == "connected"
        });
        let root = dir.path().join("checkout");
        planning_fixture(&root);
        let (p, w) = planning_project(&h, &c, &root, "linux");
        let map = register_synthetic_map(&h, &c, &p, &w, "linux");
        let expected = map_preview(&h, &c, &map, 1);
        let tmp = hub_dir.join("state").join("state.json.tmp");
        std::fs::write(
            &trigger,
            if lose_reply {
                "drop".to_owned()
            } else {
                tmp.to_str().unwrap().to_owned()
            },
        )
        .unwrap();
        let body = serde_json::json!({"request_id":"claim-fault", "expected":expected}).to_string();
        let _ = post(&h, &c, "/api/source-launches", &body);
        assert!(
            trigger.with_extension("observed").exists()
                || std::path::PathBuf::from(format!("{}.observed", trigger.display())).exists()
        );
        assert!(std::fs::read_to_string(root.join("issues/01-ticket.md"))
            .unwrap()
            .contains("Drover claim: claim-fault"));
        assert_eq!(count(&log, "tab create"), 0);
        if lose_reply {
            wait_until("one compensation diagnostic", || {
                run_view(
                    &h,
                    &c,
                    get(&h, &c, "/api/run-summaries/v1")["runs"][0]["id"]
                        .as_str()
                        .unwrap(),
                )["detail"]
                    .as_str()
                    .unwrap()
                    .contains("release could not be confirmed")
            });
            let launch_outcome = |detail: &str| {
                let (outcome, _) = detail.split_once("release could not be confirmed").unwrap();
                outcome.to_owned()
            };
            let before = get(&h, &c, "/api/run-summaries/v1")["runs"][0]["detail"].clone();
            // The next sweep's failure replaces the diagnostic rather than
            // adding one, though its connection error may read differently.
            std::thread::sleep(Duration::from_millis(5500));
            let detail = get(&h, &c, "/api/run-summaries/v1")["runs"][0]["detail"].clone();
            let detail = detail.as_str().unwrap();
            assert_eq!(
                launch_outcome(detail),
                launch_outcome(before.as_str().unwrap())
            );
            assert_eq!(
                detail.matches("release could not be confirmed").count(),
                1,
                "{detail}"
            );
        }
        h.child.kill().unwrap();
        h.child.wait().unwrap();
        if tmp.is_dir() {
            std::fs::remove_dir(&tmp).unwrap();
        }
        if down.exists() {
            std::fs::remove_file(&down).unwrap();
        }
        std::fs::write(&release_hold, "hold only the restart compensation reply").unwrap();
        h = start_remote_hub(&hub_dir, &spoke, &env);
        c = login(&h);
        wait_until("prelaunch claim compensated after restart", || {
            std::fs::read_to_string(root.join("issues/01-ticket.md"))
                .unwrap()
                .contains("Status: open")
        });
        wait_until("successful compensation reply held", || {
            std::path::PathBuf::from(format!("{}.observed", release_hold.display())).exists()
        });
        // The source is already open, while the RPC acknowledgment (and hub
        // phase commit) is intentionally held. File state alone is not readiness.
        assert_eq!(
            get(&h, &c, "/api/run-summaries/v1")["runs"][0]["source_stage"],
            "preparing"
        );
        eprintln!("controlled recovery boundary: source_open=true release_reply_held=true hub_preparing=true");
        std::fs::remove_file(&release_hold).unwrap();
        wait_until("source and hub compensation both committed", || {
            std::fs::read_to_string(root.join("issues/01-ticket.md"))
                .unwrap()
                .contains("Status: open")
                && get(&h, &c, "/api/run-summaries/v1")["runs"][0]["source_stage"] == "released"
        });
        let (status, replay) = post(&h, &c, "/api/source-launches", &body);
        assert_eq!(status, 200, "{replay}");
        assert_eq!(replay["run"]["status"], "failed");
        assert_eq!(replay["run"]["source_stage"], "released");
        assert_eq!(count(&log, "tab create"), 0);
        assert_eq!(count(&log, "agent start"), 0);
        assert!(std::fs::read_to_string(root.join("issues/04-ticket.md"))
            .unwrap()
            .contains("Status: claimed"));
    }
}

fn map_lifecycle(
    h: &Hub,
    cookie: &str,
    map: &str,
    action: &str,
    revision: Option<u64>,
) -> (u16, serde_json::Value) {
    let revision = revision.unwrap_or_else(|| {
        let (status, preview) = post(
            h,
            cookie,
            &format!("/api/maps/{map}/lifecycle/preview"),
            &serde_json::json!({"action":action}).to_string(),
        );
        assert_eq!(status, 200, "{preview}");
        preview["lifecycle_preview"]["registration_revision"]
            .as_u64()
            .unwrap()
    });
    post(
        h,
        cookie,
        &format!("/api/maps/{map}/lifecycle"),
        &serde_json::json!({"action":action,"registration_revision":revision}).to_string(),
    )
}

fn planning_maps(h: &Hub, cookie: &str) -> serde_json::Value {
    get(h, cookie, "/api/planning")["planning"].clone()
}

#[test]
fn map_archive_restore_and_detach_are_state_only_and_bound_to_the_preview() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let files: Vec<_> = ["map.md", "issues/01-ticket.md", "issues/04-ticket.md"]
        .iter()
        .map(|f| (f, std::fs::read(root.path().join(f)).unwrap()))
        .collect();
    let (status, preview) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/lifecycle/preview"),
        r#"{"action":"archive"}"#,
    );
    assert_eq!(status, 200, "{preview}");
    let preview = &preview["lifecycle_preview"];
    assert_eq!(preview["runs"], 0);
    assert_eq!(preview["attachments"], 0);
    assert_eq!(preview["claims"], 0);
    assert!(preview["source_path"].as_str().unwrap().ends_with("map.md"));
    assert!(preview["notice"]
        .as_str()
        .unwrap()
        .contains("source file is not touched"));
    // A confirmation bound to another registration revision refuses.
    let (status, stale) = map_lifecycle(&h, &c, &map, "archive", Some(99));
    assert_eq!(status, 400, "{stale}");
    assert!(stale["error"].as_str().unwrap().contains("preview again"));
    assert!(planning_maps(&h, &c)["maps"][0]["archive"].is_null());
    let (status, v) = map_lifecycle(&h, &c, &map, "archive", None);
    assert_eq!(status, 200, "{v}");
    assert!(v["map"]["archive"]["at_ms"].is_u64());
    // Frozen: no refresh, dispatch preview or duplicate registration.
    assert_eq!(
        post(&h, &c, &format!("/api/maps/{map}/refresh"), "{}").0,
        400
    );
    assert_eq!(
        post(
            &h,
            &c,
            "/api/source-launches/preview",
            &serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":2},"options":{}})
                .to_string()
        )
        .0,
        400
    );
    let (status, duplicate) = post(
        &h,
        &c,
        &format!("/api/projects/{p}/maps"),
        &serde_json::json!({"host":"local","path":"map.md","workstream_id":w}).to_string(),
    );
    assert_eq!(status, 400, "{duplicate}");
    assert!(duplicate["error"].as_str().unwrap().contains("Restore"));
    let (status, v) = map_lifecycle(&h, &c, &map, "restore", None);
    assert_eq!(status, 200, "{v}");
    assert!(v["map"]["archive"].is_null());
    assert!(v["map"]["unavailable"].is_null(), "{v}");
    assert_eq!(
        post(&h, &c, &format!("/api/maps/{map}/refresh"), "{}").0,
        200
    );
    // Detach with the source gone: nothing reads it.
    let moved = root.path().with_extension("away");
    std::fs::rename(root.path(), &moved).unwrap();
    let (status, v) = map_lifecycle(&h, &c, &map, "detach", None);
    assert_eq!(status, 200, "{v}");
    std::fs::rename(&moved, root.path()).unwrap();
    for (file, bytes) in &files {
        assert_eq!(&std::fs::read(root.path().join(file)).unwrap(), bytes);
    }
    let planning = planning_maps(&h, &c);
    assert!(planning["maps"].as_array().unwrap().is_empty());
    assert_eq!(planning["detached"][&map]["title"], "Synthetic map");
    assert_eq!(map_lifecycle(&h, &c, &map, "detach", Some(1)).0, 400);
    // Re-registering the same source is a fresh registration with a new ID.
    let fresh = register_synthetic_map(&h, &c, &p, &w, "local");
    assert_ne!(fresh, map);
    let planning = planning_maps(&h, &c);
    assert_eq!(planning["maps"][0]["registration_revision"], 1);
    assert!(planning["maps"][0]["retired_numbers"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn a_live_linked_run_blocks_map_archive_and_detach() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let panes = state.path().join("panes.json");
    write_pane_snapshot(&panes,r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"source-session","agent_status":"idle"}]}"#).unwrap();
    let h = start_with(
        state.path(),
        "demo",
        &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
    );
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let expected = map_preview(&h, &c, &map, 1);
    let body = serde_json::json!({"request_id":"lifecycle-live","expected":expected}).to_string();
    let (status, v) = post(&h, &c, "/api/source-launches", &body);
    assert_eq!(status, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_owned();
    wait_until("source launch", || {
        run_view(&h, &c, &id)["status"] == "running"
    });
    for action in ["archive", "detach"] {
        let (status, preview) = post(
            &h,
            &c,
            &format!("/api/maps/{map}/lifecycle/preview"),
            &serde_json::json!({"action":action}).to_string(),
        );
        assert_eq!(status, 200, "{preview}");
        let preview = &preview["lifecycle_preview"];
        assert_eq!(preview["runs"], 1);
        assert_eq!(preview["claims"], 1);
        assert_eq!(preview["blockers"][0]["run_id"], id);
        let (status, refused) = map_lifecycle(&h, &c, &map, action, None);
        assert_eq!(status, 400, "{refused}");
        assert!(refused["error"].as_str().unwrap().contains("blocked"));
    }
    let planning = planning_maps(&h, &c);
    assert!(planning["maps"][0]["archive"].is_null());
    assert!(
        std::fs::read_to_string(root.path().join("issues/01-ticket.md"))
            .unwrap()
            .contains("Drover claim: lifecycle-live")
    );
}

#[test]
fn map_read_timeout_does_not_start_another_blocking_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("checkout");
    planning_fixture(&root);
    let map_path = root.join("map.md").canonicalize().unwrap();
    let armed = map_path.with_extension("md.armed");
    let entered = map_path.with_extension("md.entered");
    let shim = filesystem_fault_shim(dir.path());
    let h = start_with(
        &dir.path().join("hub"),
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
            ("TEST_HOLD_MAP_READ", map_path.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (project, ws) = planning_project(&h, &cookie, &root, "local");
    let map = register_synthetic_map(&h, &cookie, &project, &ws, "local");
    let route = format!("/api/maps/{map}/refresh");
    std::fs::write(&armed, "").unwrap();
    let (status, first) = post(&h, &cookie, &route, "{}");
    assert_eq!(status, 200, "{first}");
    assert!(
        first["map"]["unavailable"]
            .as_str()
            .unwrap()
            .contains("timed out"),
        "{first}"
    );
    let (status, second) = post(&h, &cookie, &route, "{}");
    std::fs::remove_file(armed).unwrap();
    assert_eq!(status, 400, "{second}");
    assert!(
        second["error"]
            .as_str()
            .unwrap()
            .contains("map read is still in progress"),
        "{second}"
    );
    assert_eq!(std::fs::read_to_string(entered).unwrap(), "read\n");
}

#[test]
fn one_authoritative_map_cannot_be_registered_in_two_projects_or_via_alias() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    std::os::unix::fs::symlink(root.path().join("map.md"), root.path().join("alias.md")).unwrap();
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let (other, ow) = planning_project(&h, &c, root.path(), "local");
    for path in ["map.md", "alias.md"] {
        let (status, v) = post(
            &h,
            &c,
            &format!("/api/projects/{other}/maps"),
            &serde_json::json!({"host":"local","path":path,"workstream_id":ow}).to_string(),
        );
        assert_eq!(status, 400, "{v}");
    }
    let (status, v) = post(
        &h,
        &c,
        &format!("/api/projects/{p}/maps"),
        &serde_json::json!({"map_id":map,"host":"local","path":"alias.md","workstream_id":w})
            .to_string(),
    );
    assert_eq!(status, 200, "{v}");
}

#[test]
fn delayed_cross_process_claim_cannot_reverse_completed_release_cancellation() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let snapshot = drover::planning::execute_sync(drover::planning::SourceOperation::ReadMap {
        checkout: root.path().to_str().unwrap().into(),
        path: "map.md".into(),
    })
    .unwrap()
    .snapshot
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    runtime.spawn_blocking(move || {
        started_tx.send(()).unwrap();
        resume_rx.recv().unwrap();
    });
    started_rx.recv().unwrap();
    let source = drover::host::Herdr::Local(drover::herdr::HerdrClient::new("unused", "demo"));
    let timed_out = runtime
        .block_on(source.source_operation(
            drover::host::RequestIdentity {
                target: None,
                id: "delayed",
                spoke: None,
                session: "demo",
            },
            drover::planning::SourceOperation::Claim {
                checkout: root.path().to_str().unwrap().into(),
                path: "map.md".into(),
                ticket: 1,
                revision: snapshot.revision,
                token: "cancelled-worker".into(),
            },
        ))
        .unwrap_err();
    assert_eq!(timed_out.kind, "timeout");
    // The timeout drops the JoinHandle while its Claim remains queued. A different
    // process completes compensation before that blocking worker can execute.
    let release = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args([
            "tracker",
            "release",
            "--checkout",
            root.path().to_str().unwrap(),
            "--map",
            "map.md",
            "--ticket",
            "1",
            "--token",
            "cancelled-worker",
        ])
        .output()
        .unwrap();
    assert!(
        release.status.success(),
        "{}",
        String::from_utf8_lossy(&release.stderr)
    );
    resume_tx.send(()).unwrap();
    runtime.shutdown_timeout(Duration::from_secs(3));
    let replay = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args([
            "tracker",
            "claim",
            "--checkout",
            root.path().to_str().unwrap(),
            "--map",
            "map.md",
            "--ticket",
            "1",
            "--token",
            "cancelled-worker",
        ])
        .output()
        .unwrap();
    assert!(!replay.status.success());
    assert!(String::from_utf8_lossy(&replay.stderr).contains("cancelled"));
    assert!(
        std::fs::read_to_string(root.path().join("issues/01-ticket.md"))
            .unwrap()
            .contains("Status: open")
    );
    assert!(
        std::fs::read_to_string(root.path().join("issues/04-ticket.md"))
            .unwrap()
            .contains("Status: claimed")
    );
}

#[test]
fn project_map_and_owner_decisions_work_without_a_destination_workstream() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (_, p) = post(&h, &c, "/api/projects", r#"{"name":"No destination yet"}"#);
    let p = p["project"]["id"].as_str().unwrap();
    post(
        &h,
        &c,
        &format!("/api/projects/{p}/execution"),
        &serde_json::json!({"default_host":"local","checkouts":{"local":root.path()}}).to_string(),
    );
    let (status, v) = post(
        &h,
        &c,
        &format!("/api/projects/{p}/maps"),
        r#"{"host":"local","path":"map.md"}"#,
    );
    assert_eq!(status, 200, "{v}");
    assert!(v["map"]["default_workstream_id"].is_null());
    let map = v["map"]["id"].as_str().unwrap();
    let (ok, refusal) = wayfinder_command(state.path(), map, 1, "no-default-command");
    assert!(!ok, "{refusal}");
    assert!(
        refusal.to_string().contains("destination workstream"),
        "{refusal}"
    );
    assert_eq!(
        get(&h, &c, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(
        std::fs::read_to_string(root.path().join("issues/01-ticket.md"))
            .unwrap()
            .contains("Status: open")
    );
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/preview",
        &serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":1},"options":{}})
            .to_string(),
    );
    assert_eq!(status, 400, "{v}");
    let revision =
        get(&h, &c, "/api/planning")["planning"]["maps"][0]["snapshot"]["revision"].clone();
    let authority = decision_authority(&get(&h, &c, "/api/planning")["planning"]["maps"][0]);
    let body = serde_json::json!({"authority":authority,"revision":revision,"request_id":"no-destination","answer":"Use green"});
    prepare_decision(&h, &c, &format!("/api/maps/{map}/decisions/5"), &body);
    let (status, v) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &body.to_string(),
    );
    assert_eq!(status, 200, "{v}");
    let (_, w) = post(
        &h,
        &c,
        &format!("/api/projects/{p}/workstreams"),
        r#"{"name":"Later destination"}"#,
    );
    let (status,v)=post(&h,&c,"/api/source-launches/preview",&serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":1},"options":{"workstream_id":w["workstream"]["id"]}}).to_string());
    assert_eq!(status, 200, "{v}");
}

#[test]
fn local_source_confirmations_and_replays_are_bound_to_actual_herdr_selector() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let document = root.path().join("README");
    std::fs::write(&document, "Document prose").unwrap();
    let state = tempfile::tempdir().unwrap();
    let mut h = start(state.path(), "original");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let map_expected = map_preview(&h, &c, &map, 1);
    post(&h,&c,"/api/artifacts/attach",&serde_json::json!({"scope":{"kind":"workstream","id":w},"reference":{"kind":"file","host":"local","path":document},"group":"doc","title":"Readme"}).to_string());
    let attachment = get(&h, &c, "/api/artifacts")["artifact_data"]["attachments"][0]["id"].clone();
    let (_, v) = post(
        &h,
        &c,
        "/api/source-launches/preview",
        &serde_json::json!({"request":{"kind":"document","attachment_id":attachment},"options":{}})
            .to_string(),
    );
    let doc_expected = v["source_preview"].clone();
    assert_eq!(map_expected["execution_session"], "original");
    assert_eq!(doc_expected["execution_session"], "original");
    let body =
        serde_json::json!({"request_id":"existing-document","expected":doc_expected}).to_string();
    let (status, v) = post(&h, &c, "/api/source-launches", &body);
    assert_eq!(status, 200, "{v}");
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    h = start(state.path(), "replacement");
    let c = login(&h);
    for (id, expected) in [("old-map", map_expected), ("old-doc", doc_expected.clone())] {
        let (status, v) = post(
            &h,
            &c,
            "/api/source-launches",
            &serde_json::json!({"request_id":id,"expected":expected}).to_string(),
        );
        assert_eq!(status, 400, "{v}");
    }
    assert!(
        std::fs::read_to_string(root.path().join("issues/01-ticket.md"))
            .unwrap()
            .contains("Status: open")
    );
    assert_eq!(
        get(&h, &c, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (status, replay) = post(&h, &c, "/api/source-launches", &body);
    assert_eq!(status, 200, "{replay}");
    assert_eq!(replay["run"]["herdr_session"], "original");
    assert_eq!(
        get(&h, &c, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

fn prepare_decision(h: &Hub, cookie: &str, endpoint: &str, body: &serde_json::Value) {
    let (status, value) = post(h, cookie, &format!("{endpoint}/prepare"), &body.to_string());
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["decision"]["outcome"]["kind"], "not_sent", "{value}");
}

fn decision_authority(map: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({"registration":map["source"],"registration_revision":map["registration_revision"],"checkout":map["snapshot"]["checkout"],"location":map["snapshot"]["location"]})
}

#[test]
fn map_decision_recovery_reads_never_admit_unknown_or_replay_confirmed_source_writes() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let cookie = login(&h);
    let (project, workstream) = planning_project(&h, &cookie, root.path(), "local");
    let map = register_synthetic_map(&h, &cookie, &project, &workstream, "local");
    let tracked = get(&h, &cookie, "/api/planning")["planning"]["maps"][0].clone();
    let endpoint = format!("/api/maps/{map}/decisions/5");
    let body = serde_json::json!({"authority":decision_authority(&tracked),"revision":tracked["snapshot"]["revision"],"request_id":"read-only-recovery","answer":"Original synthetic recovery choice"});
    let ticket = root.path().join("issues/05-ticket.md");
    let source = root.path().join("map.md");
    let original = (
        std::fs::read(&ticket).unwrap(),
        std::fs::read(&source).unwrap(),
    );
    let status_path = format!("{endpoint}/requests/read-only-recovery");
    let unknown = get(&h, &cookie, &status_path);
    assert_eq!(unknown["decision"]["outcome"]["kind"], "uncertain");
    assert_eq!(unknown["decision"]["retry_allowed"], false);
    // Even an explicit old client POST has no proof that this legacy request was not sent.
    let (_, unknown) = post(&h, &cookie, &endpoint, &body.to_string());
    assert_eq!(unknown["outcome"]["kind"], "uncertain");
    assert_eq!(
        (
            std::fs::read(&ticket).unwrap(),
            std::fs::read(&source).unwrap()
        ),
        original
    );
    prepare_decision(&h, &cookie, &endpoint, &body);
    for _ in 0..2 {
        let never_sent = get(&h, &cookie, &status_path);
        assert_eq!(never_sent["decision"]["outcome"]["kind"], "not_sent");
        assert_eq!(never_sent["decision"]["retry_allowed"], true);
        assert_eq!(
            (
                std::fs::read(&ticket).unwrap(),
                std::fs::read(&source).unwrap()
            ),
            original
        );
    }
    let (_, committed) = post(&h, &cookie, &endpoint, &body.to_string());
    assert_eq!(committed["outcome"]["kind"], "committed", "{committed}");
    let written = (
        std::fs::read(&ticket).unwrap(),
        std::fs::read(&source).unwrap(),
    );
    let confirmed = get(&h, &cookie, &status_path);
    assert_eq!(confirmed["decision"]["outcome"]["kind"], "confirmed");
    assert_eq!(confirmed["decision"]["retry_allowed"], false);
    let (_, repeated) = post(&h, &cookie, &endpoint, &body.to_string());
    assert_eq!(repeated["outcome"]["kind"], "committed");
    assert_eq!(
        (
            std::fs::read(&ticket).unwrap(),
            std::fs::read(&source).unwrap()
        ),
        written
    );
    let record =
        get(&h, &cookie, "/api/planning")["planning"]["decisions"]["read-only-recovery"].clone();
    assert!(!record
        .to_string()
        .contains("Original synthetic recovery choice"));
    let mut changed = body;
    changed["answer"] = "Another intent cannot reuse the receipt".into();
    let (_, rejected) = post(&h, &cookie, &endpoint, &changed.to_string());
    assert_eq!(rejected["outcome"]["kind"], "uncertain");
    assert_eq!(
        (
            std::fs::read(&ticket).unwrap(),
            std::fs::read(&source).unwrap()
        ),
        written
    );
}

#[test]
fn decision_refusal_is_structured_and_cancels_delayed_writes_on_local_and_spoke_sources() {
    for remote_host in [false, true] {
        let r = remote(&[]);
        wait_host(&r.hub, &r.cookie, "decision source connected", |v| {
            v["state"] == "connected"
        });
        let root = r._dir.path().join("decision-fixture");
        planning_fixture(&root);
        let host = if remote_host { "linux" } else { "local" };
        let (p, w) = planning_project(&r.hub, &r.cookie, &root, host);
        let map = register_synthetic_map(&r.hub, &r.cookie, &p, &w, host);
        let tracked = get(&r.hub, &r.cookie, "/api/planning")["planning"]["maps"][0].clone();
        let body = serde_json::json!({"authority":decision_authority(&tracked),"revision":tracked["snapshot"]["revision"],"request_id":"stale-decision","answer":"Use green"});
        prepare_decision(
            &r.hub,
            &r.cookie,
            &format!("/api/maps/{map}/decisions/5"),
            &body,
        );
        let other = root.join("issues/02-ticket.md");
        let original = std::fs::read(&other).unwrap();
        std::fs::write(
            &other,
            "# Changed unrelated ticket\nType: task\nStatus: open\n",
        )
        .unwrap();
        let endpoint = format!("/api/maps/{map}/decisions/5");
        let (status, v) = post(&r.hub, &r.cookie, &endpoint, &body.to_string());
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["outcome"]["kind"], "refused", "{v}");
        // Even restoring identical source bytes cannot let a delayed old request write.
        std::fs::write(&other, original).unwrap();
        let (_, v) = post(&r.hub, &r.cookie, &endpoint, &body.to_string());
        assert_eq!(v["outcome"]["kind"], "refused", "{v}");
        assert!(!std::fs::read_to_string(root.join("issues/05-ticket.md"))
            .unwrap()
            .contains("## Answer"));
        let mut fresh = body;
        fresh["request_id"] = "reviewed-again".into();
        prepare_decision(&r.hub, &r.cookie, &endpoint, &fresh);
        let (_, v) = post(&r.hub, &r.cookie, &endpoint, &fresh.to_string());
        assert_eq!(v["outcome"]["kind"], "committed", "{v}");
    }
}

#[test]
fn saved_decisions_cannot_follow_host_alias_or_registration_changes() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "authority source connected", |v| {
        v["state"] == "connected"
    });
    let root = r._dir.path().join("authority-fixture");
    planning_fixture(&root);
    std::os::unix::fs::symlink(root.join("map.md"), root.join("alias.md")).unwrap();
    let (p, w) = planning_project(&r.hub, &r.cookie, &root, "local");
    post(
        &r.hub,
        &r.cookie,
        &format!("/api/projects/{p}/execution"),
        &serde_json::json!({"default_host":"local","checkouts":{"local":root,"linux":root}})
            .to_string(),
    );
    let map = register_synthetic_map(&r.hub, &r.cookie, &p, &w, "local");
    let tracked = get(&r.hub, &r.cookie, "/api/planning")["planning"]["maps"][0].clone();
    let mut body = serde_json::json!({"authority":decision_authority(&tracked),"revision":tracked["snapshot"]["revision"],"request_id":"original-authority","answer":"Stay on original host"});
    let endpoint = format!("/api/maps/{map}/decisions/5");
    prepare_decision(&r.hub, &r.cookie, &endpoint, &body);
    for (host, path) in [
        ("linux", "map.md"),
        ("linux", "alias.md"),
        ("local", "map.md"),
    ] {
        let (_, v) = post(
            &r.hub,
            &r.cookie,
            &format!("/api/projects/{p}/maps"),
            &serde_json::json!({"map_id":map,"host":host,"path":path,"workstream_id":w})
                .to_string(),
        );
        assert_eq!(
            v["map"]["snapshot"]["revision"], tracked["snapshot"]["revision"],
            "fixture paths/content should stay identical after canonicalization"
        );
        let (status, v) = post(&r.hub, &r.cookie, &endpoint, &body.to_string());
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["outcome"]["kind"], "uncertain", "{v}");
        assert!(!std::fs::read_to_string(root.join("issues/05-ticket.md"))
            .unwrap()
            .contains("## Answer"));
    }
    let latest = get(&r.hub, &r.cookie, "/api/planning")["planning"]["maps"][0].clone();
    body["authority"] = decision_authority(&latest);
    body["authority"]["registration"]["spoke_id"] = "replacement-spoke".into();
    let (_, v) = post(&r.hub, &r.cookie, &endpoint, &body.to_string());
    assert_eq!(v["outcome"]["kind"], "uncertain");
    assert!(!std::fs::read_to_string(root.join("issues/05-ticket.md"))
        .unwrap()
        .contains("## Answer"));
}

#[test]
fn timed_out_decision_worker_cannot_write_after_confirmed_no_write_refusal() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    use drover::planning::{execute_sync, DecisionRefused, SourceOperation};
    let checkout = root.path().to_str().unwrap().to_owned();
    let snapshot = execute_sync(SourceOperation::ReadMap {
        checkout: checkout.clone(),
        path: "map.md".into(),
    })
    .unwrap()
    .snapshot
    .unwrap();
    let operation = SourceOperation::Resolve {
        location: snapshot.location.clone(),
        checkout: checkout.clone(),
        path: "map.md".into(),
        ticket: 5,
        revision: snapshot.revision,
        request_id: "late-decision".into(),
        answer: "Delayed answer".into(),
        held_claim: None,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    runtime.spawn_blocking(move || {
        started_tx.send(()).unwrap();
        resume_rx.recv().unwrap();
    });
    started_rx.recv().unwrap();
    let source = drover::host::Herdr::Local(drover::herdr::HerdrClient::new("unused", "demo"));
    let error = runtime
        .block_on(source.source_operation(
            drover::host::RequestIdentity {
                target: None,
                id: "decision",
                spoke: None,
                session: "demo",
            },
            operation.clone(),
        ))
        .unwrap_err();
    assert_eq!(error.kind, "timeout");
    let other = root.path().join("issues/02-ticket.md");
    let original = std::fs::read(&other).unwrap();
    std::fs::write(&other, "# Other edit\nType: task\nStatus: open\n").unwrap();
    assert!(execute_sync(operation.clone())
        .unwrap_err()
        .is::<DecisionRefused>());
    std::fs::write(&other, original).unwrap();
    resume_tx.send(()).unwrap();
    runtime.shutdown_timeout(Duration::from_secs(3));
    assert!(execute_sync(operation).unwrap_err().is::<DecisionRefused>());
    assert!(
        !std::fs::read_to_string(root.path().join("issues/05-ticket.md"))
            .unwrap()
            .contains("## Answer")
    );
}

#[test]
fn destination_edits_and_canonical_aliases_preserve_partial_decision_authority() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipping chmod-based partial-write injection: root bypasses directory permissions; run as an unprivileged user");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    std::os::unix::fs::symlink(root.path().join("map.md"), root.path().join("alias.md")).unwrap();
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let (_, other) = post(
        &h,
        &c,
        &format!("/api/projects/{p}/workstreams"),
        r#"{"name":"Another destination"}"#,
    );
    let other = other["workstream"]["id"].as_str().unwrap();
    let tracked = get(&h, &c, "/api/planning")["planning"]["maps"][0].clone();
    let body = serde_json::json!({"authority":decision_authority(&tracked),"revision":tracked["snapshot"]["revision"],"request_id":"destination-stable","answer":"Original answer survives destination edits"});
    prepare_decision(&h, &c, &format!("/api/maps/{map}/decisions/5"), &body);
    std::fs::write(root.path().join("map.md.drover-lock"), "").unwrap();
    let readonly = ReadOnlyDirectory::new(root.path());
    let (_, partial) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &body.to_string(),
    );
    drop(readonly);
    assert_eq!(partial["outcome"]["kind"], "uncertain", "{partial}");
    assert!(
        std::fs::read_to_string(root.path().join("issues/05-ticket.md"))
            .unwrap()
            .contains("Status: resolved")
    );
    assert!(!std::fs::read_to_string(root.path().join("map.md"))
        .unwrap()
        .contains("Original answer"));
    let frozen_dispatch = map_preview(&h, &c, &map, 1);
    for (destination, path) in [
        (Some(other), "map.md"),
        (None, "map.md"),
        (Some(w.as_str()), "alias.md"),
    ] {
        let (status,v)=post(&h,&c,&format!("/api/projects/{p}/maps"),&serde_json::json!({"map_id":map,"host":"local","path":path,"workstream_id":destination}).to_string());
        assert_eq!(status, 200, "{v}");
        assert_eq!(
            v["map"]["registration_revision"],
            tracked["registration_revision"]
        );
        if destination == Some(other) {
            let (status,v)=post(&h,&c,"/api/source-launches",&serde_json::json!({"request_id":"stale-default-dispatch","expected":frozen_dispatch}).to_string());
            assert_eq!(status, 400, "{v}");
        }
    }
    let before = (
        std::fs::read(root.path().join("map.md")).unwrap(),
        std::fs::read(root.path().join("issues/05-ticket.md")).unwrap(),
    );
    let status = get(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5/requests/destination-stable"),
    );
    assert_eq!(
        status["decision"]["outcome"]["kind"], "uncertain",
        "{status}"
    );
    assert_eq!(status["decision"]["retry_allowed"], false);
    assert_eq!(
        (
            std::fs::read(root.path().join("map.md")).unwrap(),
            std::fs::read(root.path().join("issues/05-ticket.md")).unwrap()
        ),
        before
    );
    let (_, complete) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &body.to_string(),
    );
    assert_eq!(complete["outcome"]["kind"], "uncertain", "{complete}");
    let (_, replay) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &body.to_string(),
    );
    assert_eq!(replay["outcome"]["kind"], "uncertain");
    assert_eq!(
        std::fs::read_to_string(root.path().join("issues/05-ticket.md"))
            .unwrap()
            .matches("Original answer survives")
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("map.md"))
            .unwrap()
            .matches("Original answer survives")
            .count(),
        0
    );
    assert!(get(&h, &c, "/api/run-summaries/v1")["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    // A destination-only edit during an outage must not remove the old canonical pin.
    std::fs::rename(
        root.path().join("map.md"),
        root.path().join("temporarily-offline.md"),
    )
    .unwrap();
    let (_, offline) = post(
        &h,
        &c,
        &format!("/api/projects/{p}/maps"),
        &serde_json::json!({"map_id":map,"host":"local","path":"alias.md","workstream_id":null})
            .to_string(),
    );
    assert!(offline["map"]["unavailable"].is_string());
    assert_eq!(
        offline["map"]["location_binding"],
        tracked["location_binding"]
    );
    let replacement = root.path().join("replacement-boundary");
    std::fs::create_dir_all(replacement.join("issues")).unwrap();
    std::fs::write(replacement.join("map.md"), "# Different source\n").unwrap();
    fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let destination = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                std::fs::create_dir(&destination).unwrap();
                copy_tree(&entry.path(), &destination);
            } else {
                std::fs::copy(entry.path(), destination).unwrap();
            }
        }
    }
    copy_tree(&root.path().join("issues"), &replacement.join("issues"));
    std::fs::remove_file(root.path().join("alias.md")).unwrap();
    std::os::unix::fs::symlink(replacement.join("map.md"), root.path().join("alias.md")).unwrap();
    let (_, retarget) = post(&h, &c, &format!("/api/maps/{map}/refresh"), "{}");
    assert!(
        retarget["map"]["unavailable"]
            .as_str()
            .unwrap()
            .contains("another location"),
        "{retarget}"
    );
    assert_eq!(
        retarget["map"]["snapshot"]["location"],
        tracked["snapshot"]["location"]
    );
}

#[test]
fn readable_alias_retarget_before_destination_edit_keeps_original_authority() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipping chmod-based partial-write injection: root bypasses directory permissions; run as an unprivileged user");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a");
    let b = root.path().join("b");
    planning_fixture(&a);
    planning_fixture(&b);
    std::fs::write(b.join("map.md"), "# Readable replacement\n").unwrap();
    let alias = root.path().join("alias.md");
    std::os::unix::fs::symlink(a.join("map.md"), &alias).unwrap();
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let endpoint = format!("/api/projects/{p}/maps");
    let (_, registered) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"host":"local","path":"alias.md","workstream_id":w}).to_string(),
    );
    let initial = registered["map"].clone();
    let map = initial["id"].as_str().unwrap();
    assert!(initial["unavailable"].is_null(), "{registered}");
    // Leave a genuine partial decision on A before its alias moves to readable B.
    let decision = serde_json::json!({"authority":decision_authority(&initial),"revision":initial["snapshot"]["revision"],"request_id":"return-to-original","answer":"Complete only the original source"});
    prepare_decision(&h, &c, &format!("/api/maps/{map}/decisions/5"), &decision);
    std::fs::write(a.join("map.md.drover-lock"), "").unwrap();
    let readonly = ReadOnlyDirectory::new(&a);
    let (_, partial) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &decision.to_string(),
    );
    drop(readonly);
    assert_eq!(partial["outcome"]["kind"], "uncertain", "{partial}");
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(b.join("map.md"), &alias).unwrap();
    // The submitted selector is unchanged. Editing a destination is not consent to B.
    let (_, changed) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"map_id":map,"host":"local","path":"alias.md","workstream_id":null})
            .to_string(),
    );
    assert_eq!(
        changed["map"]["location_binding"], initial["location_binding"],
        "{changed}"
    );
    assert_eq!(
        changed["map"]["registration_revision"],
        initial["registration_revision"]
    );
    assert!(changed["map"]["unavailable"].is_string());
    assert_eq!(
        changed["map"]["snapshot"]["location"],
        initial["snapshot"]["location"]
    );
    assert!(changed["map"]["default_workstream_id"].is_null());
    let (status,_)=post(&h,&c,"/api/source-launches/preview",&serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":1},"options":{"workstream_id":w}}).to_string());
    assert_eq!(status, 400);
    let (_, blocked) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &decision.to_string(),
    );
    assert_eq!(blocked["outcome"]["kind"], "uncertain");
    assert!(!std::fs::read_to_string(b.join("issues/05-ticket.md"))
        .unwrap()
        .contains("## Answer"));
    // Returning to A recovers the original claim/decision identity without a new generation.
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(a.join("map.md"), &alias).unwrap();
    let (_, returned) = post(&h, &c, &format!("/api/maps/{map}/refresh"), "{}");
    assert!(returned["map"]["unavailable"].is_null());
    assert_eq!(
        returned["map"]["registration_revision"],
        initial["registration_revision"]
    );
    let (_, complete) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &decision.to_string(),
    );
    assert_eq!(complete["outcome"]["kind"], "uncertain", "{complete}");
    assert_eq!(
        std::fs::read_to_string(a.join("issues/05-ticket.md"))
            .unwrap()
            .matches("Complete only the original source")
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(a.join("map.md"))
            .unwrap()
            .matches("Complete only the original source")
            .count(),
        0
    );
    // An explicitly selected B path is a real location update, retaining map identity.
    let (_, explicit) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"map_id":map,"host":"local","path":"b/map.md","workstream_id":w})
            .to_string(),
    );
    assert!(explicit["map"]["unavailable"].is_null(), "{explicit}");
    assert_eq!(explicit["map"]["id"], initial["id"]);
    assert_eq!(
        explicit["map"]["registration_revision"].as_u64(),
        Some(initial["registration_revision"].as_u64().unwrap() + 1)
    );
    assert_ne!(
        explicit["map"]["location_binding"],
        initial["location_binding"]
    );
    std::os::unix::fs::symlink(b.join("map.md"), root.path().join("b-alias.md")).unwrap();
    let (_, same) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"map_id":map,"host":"local","path":"b-alias.md","workstream_id":null})
            .to_string(),
    );
    assert!(same["map"]["unavailable"].is_null());
    assert_eq!(
        same["map"]["registration_revision"],
        explicit["map"]["registration_revision"]
    );
    assert!(get(&h, &c, "/api/run-summaries/v1")["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(std::fs::read_to_string(b.join("issues/01-ticket.md"))
        .unwrap()
        .contains("Status: open"));
}

#[test]
fn initially_unreadable_unpinned_map_can_bind_on_first_successful_read() {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let endpoint = format!("/api/projects/{p}/maps");
    let (_, first) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"host":"local","path":"map.md","workstream_id":w}).to_string(),
    );
    let map = first["map"]["id"].as_str().unwrap();
    assert!(first["map"]["location_binding"].is_null());
    assert!(first["map"]["unavailable"].is_string());
    planning_fixture(root.path());
    let (_, readable) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"map_id":map,"host":"local","path":"map.md","workstream_id":null})
            .to_string(),
    );
    assert!(readable["map"]["unavailable"].is_null(), "{readable}");
    assert!(readable["map"]["location_binding"].is_string());
    assert_eq!(
        readable["map"]["registration_revision"],
        first["map"]["registration_revision"]
    );
}

#[test]
fn retargeted_metadata_edit_preserves_ownership_and_explicit_relocation_checks_uniqueness() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a");
    let b = root.path().join("b");
    planning_fixture(&a);
    planning_fixture(&b);
    let alias = root.path().join("alias.md");
    std::os::unix::fs::symlink(a.join("map.md"), &alias).unwrap();
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let endpoint = format!("/api/projects/{p}/maps");
    let (_, first) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"host":"local","path":"alias.md","workstream_id":w}).to_string(),
    );
    let map = first["map"]["id"].as_str().unwrap();
    let (other, other_w) = planning_project(&h, &c, &b, "local");
    let other_map = register_synthetic_map(&h, &c, &other, &other_w, "local");
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(b.join("map.md"), &alias).unwrap();
    let (status, metadata) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"map_id":map,"host":"local","path":"alias.md","workstream_id":null})
            .to_string(),
    );
    assert_eq!(status, 200, "{metadata}");
    assert!(metadata["map"]["unavailable"].is_string());
    assert_eq!(
        metadata["map"]["location_binding"],
        first["map"]["location_binding"]
    );
    assert_eq!(
        metadata["map"]["registration_revision"],
        first["map"]["registration_revision"]
    );
    assert!(metadata["map"]["default_workstream_id"].is_null());
    let (status, _) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"map_id":map,"host":"local","path":"b/map.md","workstream_id":w})
            .to_string(),
    );
    assert_eq!(status, 400);
    let data = get(&h, &c, "/api/planning");
    let still_owned = data["planning"]["maps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == other_map)
        .unwrap();
    assert!(still_owned["unavailable"].is_null());
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(a.join("map.md"), &alias).unwrap();
    let (_, returned) = post(&h, &c, &format!("/api/maps/{map}/refresh"), "{}");
    assert!(returned["map"]["unavailable"].is_null());
    assert_eq!(
        returned["map"]["registration_revision"],
        first["map"]["registration_revision"]
    );
}

#[test]
fn confirmed_lost_start_must_deliver_the_never_attempted_map_seed() {
    lost_start_first_prompt(false);
}

#[test]
fn confirmed_start_with_held_prompt_reply_is_not_repeated_after_restart() {
    lost_start_first_prompt(true);
}

fn lost_start_first_prompt(hold_prompt_reply: bool) {
    let mut r = remote(&[("FAKE_HERDR_START_DELAY", "3")]);
    let hold = r._dir.path().join("hold-prompt");
    if hold_prompt_reply {
        std::fs::write(&hold, "hold successful prompt reply").unwrap();
        r.hub.child.kill().unwrap();
        r.hub.child.wait().unwrap();
        r.hub = start_remote_hub(
            &r._dir.path().join("hub"),
            &r.spoke,
            &[
                ("FAKE_SSH_DOWN", r.down.to_str().unwrap()),
                ("FAKE_SSH_PIDFILE", r.pids.to_str().unwrap()),
                ("FAKE_SSH_PROMPT_HOLD", hold.to_str().unwrap()),
            ],
        );
        r.cookie = login(&r.hub);
    }
    let mut snapshot = json(launched_snapshot());
    snapshot["result"]["panes"][0]["agent_session"] =
        serde_json::json!("confirmed-seed-conversation");
    write_pane_snapshot(&r.panes, snapshot.to_string()).unwrap();
    wait_host(&r.hub, &r.cookie, "remote connected", |v| {
        v["state"] == "connected"
    });
    let checkout = r._dir.path().join("map-checkout");
    planning_fixture(&checkout);
    let (p, w) = planning_project(&r.hub, &r.cookie, &checkout, "linux");
    let map = register_synthetic_map(&r.hub, &r.cookie, &p, &w, "linux");
    let expected = map_preview(&r.hub, &r.cookie, &map, 1);
    let frozen_prompt = expected["settings"]["final_prompt"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, v) = post(
        &r.hub,
        &r.cookie,
        "/api/source-launches",
        &serde_json::json!({"request_id":"first-seed-proof","expected":expected}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap();
    wait_until("start accepted on spoke", || {
        count(&r.spoke_log, "agent start") == 1
    });
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_until("lost start unknown", || {
        run_view(&r.hub, &r.cookie, id)["status"] == "unknown"
    });
    let journal_path = r._dir.path().join("spoke/journal.json");
    wait_until("durable successful start with native session", || {
        let Ok(bytes) = std::fs::read(&journal_path) else {
            return false;
        };
        let Ok(j) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return false;
        };
        let entry = &j[format!("{id}:start")];
        entry["reply"]["ok"] == true && entry["reply"]["data"]["agent_session"].is_string()
    });
    assert_eq!(count(&r.spoke_log, "agent prompt"), 0);
    std::fs::remove_file(&r.down).unwrap();
    wait_host(&r.hub, &r.cookie, "same host recovers", |v| {
        v["state"] == "connected"
    });
    wait_until("same recorded conversation reconciles", || {
        let v = run_view(&r.hub, &r.cookie, id);
        v["status"] == "running" && v["verification"]["state"] == "verified"
    });
    assert!(
        std::fs::read_to_string(checkout.join("issues/01-ticket.md"))
            .unwrap()
            .contains("Drover claim: first-seed-proof")
    );
    assert_eq!(count(&r.spoke_log, "tab create"), 1);
    assert_eq!(count(&r.spoke_log, "agent start"), 1);
    eprintln!("PROVEN confirmed same-conversation start; one tab/start; retained exact claim; prompt calls={} outcome={}",count(&r.spoke_log,"agent prompt"),run_view(&r.hub,&r.cookie,id)["launch_prompt_outcome"]);
    if hold_prompt_reply {
        wait_until("successful first prompt reply held", || {
            hold.with_extension("observed").exists()
        });
        assert_eq!(count(&r.spoke_log, "agent prompt"), 1);
        assert_eq!(
            run_view(&r.hub, &r.cookie, id)["launch_prompt_outcome"],
            "sending"
        );
    } else {
        wait_until("never-attempted frozen exact-ticket seed", || {
            count(&r.spoke_log, "agent prompt") == 1
                && run_view(&r.hub, &r.cookie, id)["launch_prompt_outcome"] == "submitted"
        });
    }
    assert!(std::fs::read_to_string(&r.spoke_log)
        .unwrap()
        .contains(&frozen_prompt));
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();
    if hold_prompt_reply {
        std::fs::remove_file(&hold).unwrap();
        cut_relays(&r.pids);
    }
    r.hub = start_remote_hub(&r._dir.path().join("hub"), &r.spoke, &[]);
    r.cookie = login(&r.hub);
    wait_host(&r.hub, &r.cookie, "restarted host connected", |v| {
        v["state"] == "connected"
    });
    std::thread::sleep(Duration::from_millis(1250));
    assert_eq!(
        run_view(&r.hub, &r.cookie, id)["launch_prompt_outcome"],
        if hold_prompt_reply {
            "delivery_unknown"
        } else {
            "submitted"
        }
    );
    assert_eq!(count(&r.spoke_log, "agent prompt"), 1);
    assert_eq!(count(&r.spoke_log, "tab create"), 1);
    assert_eq!(count(&r.spoke_log, "agent start"), 1);
}

#[test]
fn failed_starting_save_releases_claim_without_any_herdr_attempt() {
    source_save_failure_releases_claim("TEST_FAIL_STARTING_SAVE");
}

#[test]
fn failed_claimed_save_releases_claim_without_any_herdr_attempt() {
    source_save_failure_releases_claim("TEST_FAIL_CLAIMED_SAVE");
}

fn source_save_failure_releases_claim(fail_stage: &str) {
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
            (fail_stage, armed.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ],
    );
    let c = login(&h);
    let root = dir.path().join("checkout");
    planning_fixture(&root);
    let (p, w) = planning_project(&h, &c, &root, "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let expected = map_preview(&h, &c, &map, 1);
    std::fs::write(&armed, "fail the Starting intent rename").unwrap();
    let (status, reply) = post(
        &h,
        &c,
        "/api/source-launches",
        &serde_json::json!({"request_id":"starting-save-fault", "expected":expected}).to_string(),
    );
    assert!(!armed.exists(), "the Starting write must actually fail");
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["run"]["status"], "failed");
    if fail_stage == "TEST_FAIL_CLAIMED_SAVE" {
        assert_eq!(reply["run"]["source_stage"], "released", "{reply}");
    }
    wait_until("failed Starting claim released", || {
        std::fs::read_to_string(root.join("issues/01-ticket.md"))
            .unwrap()
            .contains("Status: open")
    });
    assert_eq!(count(&log, "tab create"), 0);
    assert_eq!(count(&log, "agent start"), 0);
}

#[test]
fn source_worker_context_reaches_real_bridge_for_each_local_cli_without_task_rewrite() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let cookie = login(&h);
    let (p, w) = planning_project(&h, &cookie, root.path(), "local");
    let map = register_synthetic_map(&h, &cookie, &p, &w, "local");
    let expected = map_preview(&h, &cookie, &map, 1);
    let (status, value) = post(
        &h,
        &cookie,
        "/api/source-launches",
        &serde_json::json!({"request_id":"context-local","expected":expected}).to_string(),
    );
    assert_eq!(status, 200, "{value}");
    let mut run: drover::state::Run = serde_json::from_value(value["run"].clone()).unwrap();
    let task = run.launch.as_ref().unwrap().final_prompt.clone();
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_drover"));
    let socket = hub_socket(state.path());
    for cli in ["claude", "codex", "opencode"] {
        run.cli = cli.into();
        let directory = state.path().join(cli);
        std::fs::create_dir(&directory).unwrap();
        let (args, env) =
            drover::mcp::launch_setup_for_run(&directory, exe, &socket, &run).unwrap();
        let command: Vec<String> = match cli {
            "claude" => {
                let path = &args[args.iter().position(|s| s == "--mcp-config").unwrap() + 1];
                let config: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                config["mcpServers"]["drover"]["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap().into())
                    .collect()
            }
            "codex" => {
                let setting = args
                    .chunks_exact(2)
                    .find_map(|p| p[1].strip_prefix("mcp_servers.drover.args="))
                    .unwrap();
                serde_json::from_str(setting).unwrap()
            }
            _ => {
                let config: serde_json::Value =
                    serde_json::from_str(env[0].strip_prefix("OPENCODE_CONFIG_CONTENT=").unwrap())
                        .unwrap();
                config["mcp"]["servers"]["drover"]["command"]
                    .as_array()
                    .unwrap()[1..]
                    .iter()
                    .map(|v| v.as_str().unwrap().into())
                    .collect()
            }
        };
        let mut client = McpClient::from_command(exe.to_str().unwrap(), &command);
        assert_eq!(
            client.worker_context(),
            serde_json::json!({"run_id":run.id,"claim_id":"context-local","map_id":map,"ticket":1}),
            "{cli}"
        );
        assert_eq!(run.launch.as_ref().unwrap().final_prompt, task);
    }
    let context=serde_json::json!({"run_id":"different-run","claim_id":"context-local","map_id":map,"ticket":1}).to_string();
    let output = Command::new(exe)
        .args([
            "mcp",
            "--socket",
            socket.to_str().unwrap(),
            "--run",
            &run.id,
            "--worker-context",
            &context,
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("another run"));
}

#[test]
fn batch_preview_returns_single_ticket_rows_claims_nothing_and_rederives_each_row() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "original");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let batch = |tickets: serde_json::Value, options: serde_json::Value| {
        post(
            &h,
            &c,
            "/api/source-launches/batch-preview",
            &serde_json::json!({"map_id":map,"tickets":tickets,"options":options}).to_string(),
        )
    };
    // Unsorted input comes back ascending; ineligible rows show their reason.
    let (status, v) = batch(
        serde_json::json!([{"ticket":2,"prompt":"Two only"},{"ticket":4},{"ticket":1},{"ticket":3}]),
        serde_json::json!({}),
    );
    assert_eq!(status, 200, "{v}");
    let rows = v["batch_preview"]["rows"].as_array().unwrap();
    let numbers: Vec<_> = rows.iter().map(|r| r["ticket"].as_u64().unwrap()).collect();
    assert_eq!(numbers, [1, 2, 3, 4]);
    assert_eq!(rows[0]["preview"]["request"]["ticket"], 1);
    assert!(rows[0]["preview"]["options"]["prompt"].is_null());
    assert_eq!(rows[1]["preview"]["options"]["prompt"], "Two only");
    assert!(rows[2]["preview"].is_null());
    assert!(rows[2]["error"].as_str().unwrap().contains("not eligible"));
    assert!(rows[3]["error"].as_str().unwrap().contains("not eligible"));
    assert!(rows[0]["ticket_digest"].as_str().unwrap().len() > 4);
    assert!(v["batch_preview"]["hosts"]["local"]["live"].is_number());
    // The row is an ordinary single-ticket preview.
    let mut single = map_preview(&h, &c, &map, 1);
    single["source"]["revision"] = rows[0]["preview"]["source"]["revision"].clone();
    assert_eq!(single, rows[0]["preview"]);
    // Previewing claims nothing.
    assert!(
        std::fs::read_to_string(root.path().join("issues/01-ticket.md"))
            .unwrap()
            .contains("Status: open")
    );
    assert_eq!(
        get(&h, &c, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    // Bounds: empty, nine rows, duplicates and no select-all.
    for bad in [
        serde_json::json!([]),
        serde_json::json!((1..=9)
            .map(|n| serde_json::json!({"ticket":n}))
            .collect::<Vec<_>>()),
        serde_json::json!([{"ticket":1},{"ticket":1}]),
    ] {
        let (status, v) = batch(bad, serde_json::json!({}));
        assert_eq!(status, 400, "{v}");
    }
    // A sibling changing (a claim does the same) moves the whole-map revision, so
    // row 2's preview is stale to a plain launch but still its own row.
    let row2 = rows[1]["preview"].clone();
    let digest2 = rows[1]["ticket_digest"].clone();
    let ticket1 = root.path().join("issues/01-ticket.md");
    let text = std::fs::read_to_string(&ticket1).unwrap();
    std::fs::write(&ticket1, format!("{text}\nA sibling edit.\n")).unwrap();
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches",
        &serde_json::json!({"request_id":"batch-x-02","expected":row2}).to_string(),
    );
    assert_eq!(status, 400, "a stale whole-map revision cannot launch: {v}");

    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/batch-row",
        &serde_json::json!({"expected":row2,"ticket_digest":digest2}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    let fresh = v["source_preview"].clone();
    assert_ne!(fresh["source"]["revision"], row2["source"]["revision"]);
    assert_eq!(fresh["options"]["prompt"], "Two only");
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches",
        &serde_json::json!({"request_id":"batch-x-02","expected":fresh}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    // A changed ticket, changed settings or taken claim is "changed since preview".
    let (_, v) = batch(serde_json::json!([{"ticket":5}]), serde_json::json!({}));
    let row5 = v["batch_preview"]["rows"][0].clone();
    assert!(row5["preview"].is_object(), "{v}");
    let mut changed = row5["preview"].clone();
    changed["options"]["prompt"] = "tampered".into();
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/batch-row",
        &serde_json::json!({"expected":changed,"ticket_digest":row5["ticket_digest"]}).to_string(),
    );
    assert_eq!(status, 400, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("changed since preview"),
        "{v}"
    );
    let ticket5 = root.path().join("issues/05-ticket.md");
    let text = std::fs::read_to_string(&ticket5).unwrap();
    std::fs::write(&ticket5, format!("{text}\nAn owner edit.\n")).unwrap();
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/batch-row",
        &serde_json::json!({"expected":row5["preview"],"ticket_digest":row5["ticket_digest"]})
            .to_string(),
    );
    assert_eq!(status, 400, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("changed since preview"),
        "{v}"
    );
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/batch-row",
        &serde_json::json!({"expected":rows[0]["preview"],"ticket_digest":rows[0]["ticket_digest"]}).to_string(),
    );
    assert_eq!(status, 400, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("changed since preview"),
        "{v}"
    );
}

#[test]
fn batch_bodies_refuse_unknown_fields_and_digest_alone_marks_a_row_changed() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "original");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let batch = |body: serde_json::Value| {
        post(
            &h,
            &c,
            "/api/source-launches/batch-preview",
            &body.to_string(),
        )
    };
    for (body, field) in [
        (
            serde_json::json!({"map_id":map,"tickets":[{"ticket":1,"model":"x"}]}),
            "model",
        ),
        (
            serde_json::json!({"map_id":map,"tickets":[{"ticket":1,"workstream_id":"w2"}]}),
            "workstream_id",
        ),
        (
            serde_json::json!({"map_id":map,"tickets":[{"ticket":1}],"extra":1}),
            "extra",
        ),
    ] {
        let (status, v) = batch(body);
        assert_eq!(status, 400, "{v}");
        assert!(v.to_string().contains(field), "{field}: {v}");
    }
    let (status, v) =
        batch(serde_json::json!({"map_id":map,"tickets":[{"ticket":1},{"ticket":2}]}));
    assert_eq!(status, 200, "{v}");
    let rows = v["batch_preview"]["rows"].clone();
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/batch-row",
        &serde_json::json!({"expected":rows[0]["preview"],"ticket_digest":rows[0]["ticket_digest"],"extra":1}).to_string(),
    );
    assert_eq!(status, 400, "{v}");
    assert!(v.to_string().contains("extra"), "{v}");
    // Everything else equal; only the digest differs.
    for digest in [serde_json::json!("0000"), rows[1]["ticket_digest"].clone()] {
        let (status, v) = post(
            &h,
            &c,
            "/api/source-launches/batch-row",
            &serde_json::json!({"expected":rows[0]["preview"],"ticket_digest":digest}).to_string(),
        );
        assert_eq!(status, 400, "{v}");
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains("changed since preview"),
            "{v}"
        );
    }
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/batch-row",
        &serde_json::json!({"expected":rows[0]["preview"],"ticket_digest":rows[0]["ticket_digest"]}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
}
