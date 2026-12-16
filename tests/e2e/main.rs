//! End to end: real `drover hub` process, raw HTTP, fake Herdr fixture.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

mod agents;
mod authentication;
mod common;
mod launch;
mod maps;
mod priority_workflows;
mod remote;
mod startup;
mod workspaces;
use common::*;
use remote::{
    cut_relays, host_view, launched_snapshot, remote, remote_launch, spoke_rpc, start_remote_hub,
    wait_host, Remote, FAKE_SSH,
};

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
fn host_outage_dismissal_is_shared_durable_and_counts_only_affected_runs() {
    let dir = tempfile::tempdir().unwrap();
    let outage_path = dir.path().join("outage");
    std::fs::write(&outage_path, "offline").unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    let ws = store.create_workstream(&p.id, "W").unwrap();
    let current = store
        .create_run(&ws.id, "claude", dir.path().to_str().unwrap(), "demo")
        .unwrap();
    store
        .update_run(&current.id, |r| {
            r.status = drover::state::RunStatus::Running
        })
        .unwrap();
    let failed = store
        .create_run(&ws.id, "claude", dir.path().to_str().unwrap(), "demo")
        .unwrap();
    store
        .update_run(&failed.id, |r| r.status = drover::state::RunStatus::Failed)
        .unwrap();
    let foreign = store
        .create_run(
            &ws.id,
            "claude",
            dir.path().to_str().unwrap(),
            "other-session",
        )
        .unwrap();
    store
        .update_run(&foreign.id, |r| {
            r.status = drover::state::RunStatus::Running
        })
        .unwrap();
    drop(store);
    let hold = dir.path().join("hold-old-observation");
    let envs = [
        ("FAKE_HERDR_OUTAGE", outage_path.to_str().unwrap()),
        ("FAKE_HERDR_OUTAGE_HOLD", hold.to_str().unwrap()),
    ];
    let mut h = start_with(dir.path(), "demo", &envs);
    let cookie = login(&h);
    let panes = |h: &Hub, cookie: &str| {
        let (_, _, body) = req(
            h.port,
            "GET",
            "/api/panes",
            &format!("127.0.0.1:{}", h.port),
            Some(cookie),
            None,
        );
        json(&body)
    };
    let first = panes(&h, &cookie);
    let outage_id = first["outage"]["id"].as_str().unwrap();
    assert_eq!(first["affected_run_ids"], serde_json::json!([current.id]));
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/host-warning/dismiss",
            &serde_json::json!({"outage_id":outage_id}).to_string()
        )
        .0,
        200
    );
    assert_eq!(panes(&h, &cookie)["outage"]["dismissed"], true);
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    drop(h);
    h = start_with(dir.path(), "demo", &envs);
    let cookie = login(&h);
    let after = panes(&h, &cookie);
    assert_eq!(after["outage"]["id"], outage_id);
    assert_eq!(after["outage"]["started_ms"], first["outage"]["started_ms"]);
    assert_eq!(after["outage"]["dismissed"], true);
    assert_eq!(after["affected_run_ids"], first["affected_run_ids"]);
    std::thread::scope(|scope| {
        std::fs::write(&hold, "hold").unwrap();
        let stale = scope.spawn(|| panes(&h, &cookie));
        wait_until("old outage observation held", || {
            hold.with_extension("observed").exists()
        });
        std::fs::remove_file(&outage_path).unwrap();
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            std::fs::remove_file(&hold).unwrap();
        });
        wait_until("healthy observation after outage clears", || {
            panes(&h, &cookie)["outage"].is_null()
        });
        stale.join().unwrap();
    });
    std::fs::write(&outage_path, "offline again").unwrap();
    wait_until("new undismissed outage", || {
        panes(&h, &cookie)["outage"]["dismissed"] == false
    });
    let next = panes(&h, &cookie);
    assert_ne!(next["outage"]["id"], outage_id);
    assert_eq!(next["outage"]["dismissed"], false);
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/host-warning/dismiss",
            &serde_json::json!({"outage_id":outage_id}).to_string()
        )
        .0,
        400
    );
}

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
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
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

/// Observe for more than two 2-second monitor/wake cycles. A one-shot read
/// immediately after a reply cannot exclude work queued by that reply.
fn assert_call_counts_stay(log: &std::path::Path, expected: &[(&str, usize)]) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        for (needle, wanted) in expected {
            assert_eq!(
                count(log, needle),
                *wanted,
                "unexpected asynchronous {needle}"
            );
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn write_pane_snapshot(path: &std::path::Path, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    let mut staged = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    staged.write_all(bytes.as_ref())?;
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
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

#[test]
fn normal_session_default_survives_restart_and_never_falls_back_from_an_override() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    let env = [
        ("FAKE_HERDR_ALLOW_SESSION", "default"),
        ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ("HERDR_SESSION", "inherited-other-session"),
        ("HERDR_SOCKET_PATH", "/not-the-configured-endpoint"),
    ];
    let hub = start_selection(dir.path(), None, FAKE_HERDR, &env, &[]);
    let cookie = login(&hub);
    assert_eq!(get(&hub, &cookie, "/api/panes")["herdr_session"], "default");
    let ws = workstream(&hub, &cookie);
    let (st, adopted) = post(
        &hub,
        &cookie,
        &format!("/api/workstreams/{ws}/adopt"),
        r#"{"pane_id":"w1:p1"}"#,
    );
    assert_eq!(st, 200, "{adopted}");
    let id = adopted["run"]["id"].as_str().unwrap();
    assert_eq!(
        run_view(&hub, &cookie, id)["verification"]["state"],
        "verified"
    );
    drop(hub);

    let hub = start_selection(dir.path(), None, FAKE_HERDR, &env, &[]);
    let cookie = login(&hub);
    assert_eq!(run_view(&hub, &cookie, id)["herdr_session"], "default");
    assert_eq!(
        post(&hub, &cookie, &format!("/api/runs/{id}/focus"), "").0,
        200
    );
    drop(hub);

    // Both selectors expose identical synthetic pane/terminal/conversation IDs.
    // The explicitly different server selection must still refuse old controls.
    let hub = start_selection(dir.path(), Some("demo"), FAKE_HERDR, &env, &[]);
    let cookie = login(&hub);
    assert_eq!(
        run_view(&hub, &cookie, id)["verification"]["state"],
        "unverified"
    );
    let before = count(&log, "agent focus");
    assert_eq!(
        post(&hub, &cookie, &format!("/api/runs/{id}/focus"), "").0,
        400
    );
    assert_eq!(count(&log, "agent focus"), before);
    drop(hub);

    let missing = start_selection(dir.path(), Some("unavailable-named"), FAKE_HERDR, &env, &[]);
    let cookie = login(&missing);
    assert_eq!(
        get(&missing, &cookie, "/api/panes")["error"]["kind"],
        "unavailable"
    );
    drop(missing);

    // An unavailable normal endpoint is also visible, rather than choosing demo.
    let unavailable = start_selection(dir.path(), None, FAKE_HERDR, &[], &[]);
    let cookie = login(&unavailable);
    assert_eq!(
        get(&unavailable, &cookie, "/api/panes")["error"]["kind"],
        "unavailable"
    );
}

#[test]
fn a_fifo_artifact_is_refused_without_holding_the_hub_store() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("document.fifo");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let (_, project) = post(&h, &cookie, "/api/projects", r#"{"name":"P"}"#);
    let project_id = project["project"]["id"].as_str().unwrap();
    let body=serde_json::json!({"scope":{"kind":"project","id":project_id},"reference":{"kind":"file","host":"local","path":fifo},"group":"doc"}).to_string();
    let port = h.port;
    let owner = cookie.clone();
    let (send, receive) = std::sync::mpsc::channel();
    let request = std::thread::spawn(move || {
        let response = req(
            port,
            "POST",
            "/api/artifacts/attach",
            &format!("127.0.0.1:{port}"),
            Some(&owner),
            Some(&body),
        );
        send.send(response).ok();
    });
    let response = match receive.recv_timeout(Duration::from_secs(2)) {
        Ok(response) => response,
        Err(error) => {
            drop(h);
            panic!("FIFO blocked hub request: {error}")
        }
    };
    request.join().unwrap();
    assert_eq!(response.0, 400);
    assert!(response.2.contains("regular file"));
    assert_eq!(
        req(
            h.port,
            "GET",
            "/api/overview",
            &format!("127.0.0.1:{}", h.port),
            Some(&cookie),
            None
        )
        .0,
        200
    );
}

#[test]
fn web_doctor_uses_the_existing_remote_spoke_route_and_claude_only_context() {
    let dir = tempfile::tempdir().unwrap();
    let spoke = start_spoke(&dir.path().join("spoke"), &[]);
    let state = dir.path().join("hub");
    let log = dir.path().join("ssh-args");
    let args = vec![
        "--host".into(),
        "linux=fakehost".into(),
        "--ssh-bin".into(),
        FAKE_SSH.into(),
        "--remote-drover".into(),
        env!("CARGO_BIN_EXE_drover").into(),
        "--spoke-socket".into(),
        spoke.socket.to_str().unwrap().into(),
    ];
    let h = start_args(
        &state,
        "demo",
        FAKE_HERDR,
        &[("FAKE_SSH_LOG", log.to_str().unwrap())],
        &args,
    );
    let c = login(&h);
    wait_until("remote diagnostic route", || {
        get(&h, &c, "/api/hosts")["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|host| host["id"] == "linux" && host["state"] == "connected")
    });
    let settings = get(&h, &c, "/api/settings");
    let response = get(&h, &c, "/api/diagnostics/linux");
    assert_eq!(response["ok"], true, "{response}");
    let checks = response["diagnostics"]["checks"].as_array().unwrap();
    assert!(checks.len() > 3, "{response}");
    for row in checks {
        assert_eq!(row["host"], "linux");
        assert_eq!(row["target"]["session"], "demo");
        if let Some(remedy) = row["remedy"].as_str() {
            assert!(remedy.starts_with("ssh 'fakehost'"), "{row}");
        }
    }
    assert!(checks.iter().any(|row| row["check"] == "claude version"));
    assert!(!checks
        .iter()
        .any(|row| row["check"] == "codex version" || row["check"] == "opencode version"));
    assert!(checks
        .iter()
        .any(|row| row["check"] == "SSH spoke connection"));
    assert_eq!(
        get(&h, &c, "/api/settings")["settings"]["revision"],
        settings["settings"]["revision"]
    );
    let transport = std::fs::read_to_string(log).unwrap();
    assert!(transport.contains("StrictHostKeyChecking=yes"));
    assert!(transport.contains("UpdateHostKeys=no"));
}

#[test]
fn remote_diagnostics_cap_checkouts_and_report_the_omission_like_the_local_path() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    for n in 0..(drover::MAX_CHECKOUTS + 1) {
        let checkout = r._dir.path().join(format!("checkout-{n:02}"));
        std::fs::create_dir_all(&checkout).unwrap();
        let (_, project) = post(
            &r.hub,
            &r.cookie,
            "/api/projects",
            &serde_json::json!({"name": format!("P{n}")}).to_string(),
        );
        let pid = project["project"]["id"].as_str().unwrap().to_string();
        assert_eq!(
            post(
                &r.hub,
                &r.cookie,
                &format!("/api/projects/{pid}/execution"),
                &serde_json::json!({"default_host":"linux","checkouts":{"linux":checkout}})
                    .to_string()
            )
            .0,
            200
        );
    }
    let response = get(&r.hub, &r.cookie, "/api/diagnostics/linux");
    assert_eq!(response["ok"], true, "{response}");
    let checks = response["diagnostics"]["checks"].as_array().unwrap();
    let rendered = response.to_string();
    assert!(
        !rendered.contains("older spoke") && !rendered.contains("Older spokes"),
        "{rendered}"
    );
    assert!(
        checks.iter().any(|c| c["check"] == "claude version"),
        "{rendered}"
    );
    assert_eq!(
        checks
            .iter()
            .filter(|c| c["check"]
                .as_str()
                .is_some_and(|n| n.starts_with("checkout /")))
            .count(),
        drover::MAX_CHECKOUTS
    );
    assert!(
        checks.iter().any(|c| c["check"] == "checkout limit"),
        "{rendered}"
    );
}

#[test]
fn remote_diagnostics_skip_an_over_long_checkout_path_and_report_the_omission() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    let normal = r._dir.path().join("normal-checkout");
    std::fs::create_dir_all(&normal).unwrap();
    let long = format!("/{}", "a".repeat(drover::MAX_PATH_BYTES));
    for (name, checkout) in [
        ("Normal", normal.to_str().unwrap()),
        ("Long", long.as_str()),
    ] {
        let (_, project) = post(
            &r.hub,
            &r.cookie,
            "/api/projects",
            &serde_json::json!({"name": name}).to_string(),
        );
        let pid = project["project"]["id"].as_str().unwrap().to_string();
        assert_eq!(
            post(
                &r.hub,
                &r.cookie,
                &format!("/api/projects/{pid}/execution"),
                &serde_json::json!({"default_host":"linux","checkouts":{"linux":checkout}})
                    .to_string()
            )
            .0,
            200
        );
    }
    let response = get(&r.hub, &r.cookie, "/api/diagnostics/linux");
    assert_eq!(response["ok"], true, "{response}");
    let checks = response["diagnostics"]["checks"].as_array().unwrap();
    let rendered = response.to_string();
    assert!(
        !rendered.contains("older spoke") && !rendered.contains("Older spokes"),
        "{rendered}"
    );
    assert!(
        checks.iter().any(|c| c["check"] == "claude version"),
        "{rendered}"
    );
    assert!(
        checks
            .iter()
            .any(|c| c["check"].as_str() == Some(&format!("checkout {}", normal.display()))),
        "{rendered}"
    );
    assert!(
        checks.iter().any(|c| c["check"] == "checkout path length"),
        "{rendered}"
    );
}

#[test]
fn web_doctor_has_structured_totals_exact_targets_and_refuses_unsupported_probes() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let probe_log = dir.path().join("diagnostic-calls");
    let herdr = dir.path().join("herdr");
    std::fs::write(&herdr,format!("#!/bin/sh\ncase \"$1\" in --version|integration) printf '%s\\n' \"$*\" >> '{}';; esac\nexec '{}' \"$@\"\n",probe_log.display(),FAKE_HERDR)).unwrap();
    std::fs::set_permissions(&herdr, std::fs::Permissions::from_mode(0o700)).unwrap();
    let h = start_bin(dir.path(), "demo", herdr.to_str().unwrap(), &[]);
    let c = login(&h);
    let response = get(&h, &c, "/api/diagnostics/local");
    assert_eq!(response["ok"], true, "{response}");
    let report = &response["diagnostics"];
    let checks = report["checks"].as_array().unwrap();
    for row in checks {
        assert_eq!(row["host"], "local");
        assert_eq!(row["target"]["session"], "demo");
        assert!(row["method"].as_str().unwrap().len() > 3);
        assert!(row["context"].as_str().unwrap().len() > 3);
        assert!(row["observed_ms"].as_u64().unwrap() > 0);
        assert_eq!(row["ok"], row["outcome"] == "pass");
    }
    for outcome in ["pass", "fail", "warn", "unable_to_determine"] {
        assert_eq!(
            report["totals"][outcome].as_u64().unwrap() as usize,
            checks
                .iter()
                .filter(|row| row["outcome"] == outcome)
                .count()
        );
    }
    assert!(checks.iter().any(|row| row["check"] == "MCP hub socket"));
    assert!(checks
        .iter()
        .any(|row| row["check"] == "service environment"));
    let before = std::fs::read(&probe_log).unwrap();
    let settings = get(&h, &c, "/api/settings");
    let mut config = settings["settings"]["stored"].clone();
    config["local_target"] = serde_json::json!({"backend":"core","session":"unsupported-demo","socket":null,"machine":null});
    let (_, saved) = post(
        &h,
        &c,
        "/api/settings",
        &serde_json::json!({"revision":settings["settings"]["revision"],"config":config})
            .to_string(),
    );
    assert_eq!(saved["ok"], true, "{saved}");
    let refused = get(&h, &c, "/api/diagnostics/local");
    assert_eq!(refused["diagnostics"]["checks"][0]["outcome"], "fail");
    assert_eq!(
        refused["diagnostics"]["checks"][0]["target"]["backend"],
        "core"
    );
    assert_eq!(
        std::fs::read(probe_log).unwrap(),
        before,
        "unsupported target must not invoke a fallback probe"
    );
}

#[test]
fn doctor_reports_missing_dependencies_checkouts_and_mcp_connections_without_writes() {
    let dir = tempfile::tempdir().unwrap();
    let authentication = synthetic_authentication();
    let output = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args([
            "doctor",
            "--cli",
            "claude",
            "--herdr-bin",
            "/nonexistent-herdr",
            "--checkout",
            "/nonexistent-checkout",
            "--socket",
            "/nonexistent-hub",
            "--run",
            "missing",
        ])
        .env(
            "PATH",
            synthetic_authentication_path(authentication.path(), &[]),
        )
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let checks: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let check = |name: &str| {
        checks
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == name)
            .unwrap()
            .clone()
    };
    for name in [
        "herdr version",
        "herdr connection",
        "Herdr integration status",
        "checkout /nonexistent-checkout",
        "MCP hub socket",
        "MCP run scope",
    ] {
        assert_eq!(check(name)["ok"], false, "{name}");
    }
    assert!(check("Herdr integration status")["detail"]
        .as_str()
        .unwrap()
        .contains("nonexistent-herdr"));
    assert!(
        !checks
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["check"] == "claude session integration"),
        "a failed query cannot diagnose an individual integration"
    );
    assert_eq!(check("MCP stdio protocol")["ok"], true);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn recover_cli_needs_only_surviving_ledger_and_never_creates_daemon_state() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = ledger_file(dir.path());
    let record = serde_json::json!({"id":"synthetic","at_ms":1,"kind":"artifact_reported","actor":"agent","project_id":"p","project_name":"Synthetic project","workstream_id":"w","workstream_name":"Released work","run_id":"run","artifact_id":"a","reference":"https://example.org/published-plan","outcome":null});
    std::fs::write(&ledger, format!("{record}\n{{torn-tail")).unwrap();
    let before = std::fs::read(&ledger).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["recover", "--ledger"])
        .arg(&ledger)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outline: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(outline["projects"]["p"]["names"][0], "Synthetic project");
    assert_eq!(
        outline["projects"]["p"]["workstreams"]["w"]["references"][0],
        "https://example.org/published-plan"
    );
    assert_eq!(std::fs::read(&ledger).unwrap(), before);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn doctor_fix_runs_the_herdr_integration_fix_and_keeps_stdout_the_recheck_array() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("installed");
    let herdr = dir.path().join("herdr");
    std::fs::write(
        &herdr,
        format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n\"--version \") echo 'herdr 0.9.5';;\n\"integration status\") if [ -f '{m}' ]; then echo 'claude: current (synthetic)'; else echo 'claude: missing'; fi;;\n\"integration install\") test \"$3\" = claude && : > '{m}';;\n*) exit 1;;\nesac\n",
            m = marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&herdr, std::fs::Permissions::from_mode(0o700)).unwrap();
    let authentication = synthetic_authentication();
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["doctor", "--cli", "claude", "--herdr-bin"])
            .arg(&herdr)
            .args(extra)
            .env(
                "PATH",
                synthetic_authentication_path(authentication.path(), &[]),
            )
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let integration = |out: &std::process::Output| {
        let checks: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        checks
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == "claude session integration")
            .unwrap()
            .clone()
    };
    let plain = run(&[]);
    assert_eq!(integration(&plain)["outcome"], "fail");
    assert!(!marker.exists(), "plain doctor is read-only");
    let dry = run(&["--fix", "--dry-run"]);
    assert!(!marker.exists(), "dry run changes nothing");
    assert!(String::from_utf8_lossy(&dry.stderr).contains("would run"));
    assert_eq!(integration(&dry)["outcome"], "fail");
    let fixed = run(&["--fix"]);
    let stderr = String::from_utf8_lossy(&fixed.stderr);
    assert!(marker.exists(), "{stderr}");
    assert!(
        stderr.contains("integration' 'install' 'claude'"),
        "{stderr}"
    );
    assert!(
        stderr.contains("Before") && stderr.contains("After"),
        "{stderr}"
    );
    let after = integration(&fixed);
    assert_eq!(after["outcome"], "pass");
    let before = integration(&plain);
    let keys = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&before), keys(&after), "no new stdout fields");
    assert!(
        run(&["--yes"]).status.code() == Some(2),
        "--yes requires --fix"
    );
}

#[test]
fn doctor_fix_vendor_installer_is_gated_probes_install_locations_and_never_runs_here() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let herdr = bin.join("herdr");
    std::fs::write(
        &herdr,
        "#!/bin/sh\ncase \"$1 $2\" in\n\"--version \") echo 'herdr 0.9.5';;\n\"integration status\") echo 'claude: current (synthetic)';;\n*) exit 1;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&herdr, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Fake HOME: nothing real is probed, installed or written. PATH holds only
    // the fake Herdr, so claude is missing from PATH.
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["doctor", "--cli", "claude", "--herdr-bin"])
            .arg(&herdr)
            .args(extra)
            .env("PATH", &bin)
            .env("HOME", &home)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let claude_version = |out: &std::process::Output| {
        let checks: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        checks
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == "claude version")
            .unwrap()
            .clone()
    };
    // probe-missing, no --yes: the exact installer is printed and skipped.
    let plain = run(&[]);
    assert_eq!(claude_version(&plain)["outcome"], "fail");
    assert!(
        !String::from_utf8_lossy(&plain.stderr).contains("$ "),
        "plain doctor runs nothing"
    );
    let skipped = run(&["--fix"]);
    let stderr = String::from_utf8_lossy(&skipped.stderr);
    assert!(stderr.contains("https://claude.ai/install.sh"), "{stderr}");
    assert!(stderr.contains("skipped, needs --yes"), "{stderr}");
    assert_eq!(claude_version(&skipped)["outcome"], "fail");
    // --dry-run with --yes shows what would run and runs nothing.
    let dry = run(&["--fix", "--yes", "--dry-run"]);
    let stderr = String::from_utf8_lossy(&dry.stderr);
    assert!(stderr.contains("would run: 'bash' '-c'"), "{stderr}");
    assert!(std::fs::read_dir(&home).unwrap().next().is_none());
    // An unusable HOME never installs blind, even with --yes.
    for bad in [None, Some(""), Some("relative/home")] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
        command
            .args(["doctor", "--cli", "claude", "--fix", "--yes", "--herdr-bin"])
            .arg(&herdr)
            .env("PATH", &bin)
            .current_dir(dir.path());
        match bad {
            Some(value) => command.env("HOME", value),
            None => command.env_remove("HOME"),
        };
        let out = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr
                .contains("skipped, cannot probe install locations: HOME is not an absolute path"),
            "{stderr}"
        );
        assert!(
            !stderr.contains("  ok") && !stderr.contains("failed ("),
            "{stderr}"
        );
    }
    // probe-found: an executable at a fixed install location is reported, not installed.
    let installed = home.join(".local/bin/claude");
    std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
    std::fs::write(&installed, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&installed, std::fs::Permissions::from_mode(0o755)).unwrap();
    let found = run(&["--fix", "--yes"]);
    let stderr = String::from_utf8_lossy(&found.stderr);
    assert!(stderr.contains("installed but not on PATH"), "{stderr}");
    assert!(stderr.contains(installed.to_str().unwrap()), "{stderr}");
    assert!(!stderr.contains("curl"), "{stderr}");
    assert_eq!(claude_version(&found)["outcome"], "fail");
}

#[test]
fn doctor_fix_dry_run_never_creates_or_locks_a_state_directory() {
    // Covers: --fix --dry-run with --state-dir must not create the directory
    // (the PATH-refresh blocker probe is lazy and skipped on a dry run), and a
    // state without a service plans no refresh. Nothing reaches launchd/systemd.
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("typo");
    for extra in [&["--dry-run"][..], &["--yes", "--dry-run"][..]] {
        let out = Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["doctor", "--cli", "claude", "--fix"])
            .args(extra)
            .arg("--state-dir")
            .arg(&missing)
            .env("PATH", root.path())
            .env("HOME", root.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !missing.exists(),
            "{extra:?} created the state dir: {stderr}"
        );
        assert!(!stderr.contains("'service' 'uninstall'"), "{stderr}");
    }
}

#[test]
fn version_and_doctor_report_the_build_label() {
    // Real: the compiled binary and the label its build script recorded.
    let label = env!("DROVER_BUILD_LABEL");
    let version = Command::new(env!("CARGO_BIN_EXE_drover"))
        .arg("--version")
        .output()
        .unwrap();
    let version = String::from_utf8(version.stdout).unwrap();
    assert!(version.contains(label), "{version}");
    let checks = doctor_output(&[]);
    let build = diagnostic(&checks, "Drover build");
    assert_eq!(build["ok"], true);
    assert!(build["detail"].as_str().unwrap().contains(label), "{build}");
    assert!(build["target"].is_null(), "{build}");
    let probe = diagnostic(&checks, "standalone TUI probe target");
    assert_eq!(probe["target"]["session"], "demo", "{probe}");
}

#[test]
fn doctor_hub_connectivity_does_not_depend_on_herdr_snapshot_latency() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let slow = dir.path().join("slow-herdr");
    std::fs::write(
        &slow,
        format!(
            "#!/bin/sh\nif [ \"$3 $4\" = 'api snapshot' ]; then sleep 6; fi\nexec '{}' \"$@\"\n",
            FAKE_HERDR
        ),
    )
    .unwrap();
    std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    let w = store.create_workstream(&p.id, "W").unwrap();
    let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    store
        .update_run(&run.id, |r| r.status = drover::state::RunStatus::Running)
        .unwrap();
    drop(store);
    let _hub = start_bin(dir.path(), "demo", slow.to_str().unwrap(), &[]);
    let start = Instant::now();
    let checks = doctor_output(&["--socket", hub_socket(dir.path()).to_str().unwrap()]);
    assert_eq!(
        diagnostic(&checks, "MCP hub socket")["ok"],
        true,
        "{checks}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "hub connectivity waited for Herdr"
    );
}

#[test]
fn doctor_distinguishes_mcp_prerequisites_from_run_scoped_report_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, launched_snapshot()).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let failed_cwd = dir.path().join("no-tab");
    std::fs::create_dir(&failed_cwd).unwrap();
    let (_, failed) = launch(&h, &cookie, &ws, failed_cwd.to_str().unwrap());
    assert_eq!(failed["run"]["status"], "failed");
    let socket = hub_socket(dir.path());
    let failed_checks = doctor_output(&[
        "--socket",
        socket.to_str().unwrap(),
        "--run",
        failed["run"]["id"].as_str().unwrap(),
    ]);
    assert_eq!(diagnostic(&failed_checks, "MCP hub socket")["ok"], true);
    assert_eq!(diagnostic(&failed_checks, "MCP stdio protocol")["ok"], true);
    assert_eq!(diagnostic(&failed_checks, "MCP run scope")["ok"], false);
    assert_eq!(
        diagnostic(&failed_checks, "MCP run report evidence")["ok"],
        false
    );
    let (_, running) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run = running["run"]["id"].as_str().unwrap();
    let args = ["--socket", socket.to_str().unwrap(), "--run", run];
    assert_eq!(
        diagnostic(&doctor_output(&args), "MCP run report evidence")["ok"],
        false
    );
    let cfg = dir.path().join("state/mcp").join(format!("{run}.json"));
    let mut bridge = McpClient::from_config(cfg.to_str().unwrap());
    assert!(
        !bridge
            .tool(
                "drover_report_status",
                serde_json::json!({"message":"synthetic report evidence"})
            )
            .0
    );
    let checks = doctor_output(&args);
    let evidence = diagnostic(&checks, "MCP run report evidence");
    assert_eq!(evidence["ok"], true);
    assert!(evidence["detail"].as_str().unwrap().contains("last-known"));
    assert!(evidence["detail"]
        .as_str()
        .unwrap()
        .contains("current CLI attachment remains unverified"));
}

#[test]
fn doctor_displays_stored_core_and_pinned_tui_targets_separately_from_its_probe() {
    use drover::herdr::{HerdrBackend, HerdrTarget};
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("Target diagnostics").unwrap();
    let ws = store.create_workstream(&project.id, "Runs").unwrap();
    let core = store
        .create_run(&ws.id, "codex", "/tmp", "core-demo")
        .unwrap();
    let pinned = store
        .create_run(&ws.id, "codex", "/tmp", "pinned-elsewhere")
        .unwrap();
    let missing = store.create_run(&ws.id, "codex", "/tmp", "demo").unwrap();
    store
        .update_run(&core.id, |run| {
            run.herdr_target = Some(HerdrTarget {
                backend: HerdrBackend::Core,
                session: "core-demo".into(),
                socket: Some("/tmp/core-demo.sock".into()),
                machine: None,
            });
            run.status = drover::state::RunStatus::Running;
        })
        .unwrap();
    store
        .update_run(&pinned.id, |run| {
            run.status = drover::state::RunStatus::Running
        })
        .unwrap();
    store
        .update_run(&missing.id, |run| {
            run.herdr_target = None;
            run.status = drover::state::RunStatus::Running;
        })
        .unwrap();
    drop(store);
    let _hub = start(dir.path(), "demo");
    let socket = hub_socket(dir.path());
    let inspect = |run: Option<&str>| {
        let authentication = synthetic_authentication();
        let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
        command
            .env(
                "PATH",
                synthetic_authentication_path(authentication.path(), &[]),
            )
            .args([
                "doctor",
                "--cli",
                "codex",
                "--herdr-bin",
                FAKE_HERDR,
                "--socket",
                socket.to_str().unwrap(),
            ]);
        if let Some(run) = run {
            command.args(["--run", run]);
        }
        let output = command.output().unwrap();
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let checks = inspect(Some(&core.id));
    let target = diagnostic(&checks, "run Herdr target");
    assert_eq!(target["ok"], false);
    let detail = target["detail"].as_str().unwrap();
    for expected in ["core", "core-demo", "/tmp/core-demo.sock", "unsupported"] {
        assert!(detail.contains(expected), "{checks}");
    }
    assert_eq!(diagnostic(&checks, "run target verification")["ok"], false);
    let probe = diagnostic(&checks, "standalone TUI probe target")["detail"]
        .as_str()
        .unwrap();
    assert!(
        probe.contains("session default") && probe.contains("does not identify or retarget"),
        "{checks}"
    );
    let checks = inspect(Some(&pinned.id));
    assert!(
        diagnostic(&checks, "run Herdr target")["detail"]
            .as_str()
            .unwrap()
            .contains("pinned-elsewhere"),
        "{checks}"
    );
    assert_eq!(diagnostic(&checks, "run target verification")["ok"], false);
    assert!(
        diagnostic(&checks, "run target verification")["detail"]
            .as_str()
            .unwrap()
            .contains("differs"),
        "{checks}"
    );
    let checks = inspect(Some(&missing.id));
    assert_eq!(diagnostic(&checks, "run Herdr target")["ok"], false);
    assert!(diagnostic(&checks, "run Herdr target")["detail"]
        .as_str()
        .unwrap()
        .contains("no standalone probe target was substituted"));
    let checks = inspect(None);
    assert!(
        diagnostic(&checks, "hub Herdr target: local")["detail"]
            .as_str()
            .unwrap()
            .contains("demo"),
        "{checks}"
    );
}

#[test]
fn doctor_rejects_a_listable_checkout_that_cannot_be_traversed() {
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let checkout = dir.path().join("list-only");
    std::fs::create_dir(&checkout).unwrap();
    std::fs::set_permissions(&checkout, std::fs::Permissions::from_mode(0o444)).unwrap();
    let authentication = synthetic_authentication();
    let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
    command
        .env(
            "PATH",
            synthetic_authentication_path(authentication.path(), &[]),
        )
        .args([
            "doctor",
            "--cli",
            "claude",
            "--herdr-bin",
            "/nonexistent-herdr",
            "--checkout",
        ])
        .arg(&checkout);
    if unsafe { libc::geteuid() } == 0 {
        // Keep the explicitly unprivileged child on synthetic executables too.
        std::fs::set_permissions(
            authentication.path(),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        for cli in ["claude", "codex", "opencode"] {
            std::fs::set_permissions(
                authentication.path().join(cli),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        command.uid(65534).gid(65534);
    }
    let output = command.output().unwrap();
    std::fs::set_permissions(&checkout, std::fs::Permissions::from_mode(0o755)).unwrap();
    let checks: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        diagnostic(&checks, &format!("checkout {}", checkout.display()))["ok"],
        false
    );
}

#[test]
fn doctor_ssh_forces_host_verification_without_enrolling_or_updating_keys() {
    let dir = tempfile::tempdir().unwrap();
    let spoke = start_spoke(&dir.path().join("spoke"), &[]);
    let log = dir.path().join("ssh-args");
    use std::os::unix::fs::PermissionsExt;
    let known_hosts = dir.path().join("known_hosts");
    let original = "fakehost ssh-ed25519 SYNTHETIC_KEY\n";
    std::fs::write(&known_hosts, original).unwrap();
    let ssh = dir.path().join("ssh");
    std::fs::write(
        &ssh,
        format!(
            "#!/bin/sh\nexec '{}' -o 'UserKnownHostsFile={}' \"$@\"\n",
            FAKE_SSH,
            known_hosts.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let authentication = synthetic_authentication();
    let output = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args([
            "doctor",
            "--cli",
            "claude",
            "--herdr-bin",
            FAKE_HERDR,
            "--herdr-session",
            "demo",
            "--host",
            "fakehost",
            "--ssh-bin",
            ssh.to_str().unwrap(),
            "--remote-drover",
            env!("CARGO_BIN_EXE_drover"),
            "--spoke-socket",
        ])
        .arg(&spoke.socket)
        .env(
            "PATH",
            synthetic_authentication_path(authentication.path(), &[]),
        )
        .env("FAKE_SSH_LOG", &log)
        .output()
        .unwrap();
    let checks: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(diagnostic(&checks, "SSH spoke connection")["ok"], true);
    // Real spoke process from this same binary, over the synthetic ssh stand-in.
    let detail = diagnostic(&checks, "SSH spoke connection")["detail"]
        .as_str()
        .unwrap();
    let label = env!("DROVER_BUILD_LABEL");
    assert!(
        detail.contains(&format!("Spoke build: {label}; hub build: {label}")),
        "{detail}"
    );
    assert_eq!(diagnostic(&checks, "herdr version")["ok"], true);
    assert_eq!(
        diagnostic(&checks, "claude session integration")["ok"],
        true
    );
    let args = std::fs::read_to_string(log).unwrap();
    assert!(args.contains("-o StrictHostKeyChecking=yes"));
    assert!(args.contains("-o UpdateHostKeys=no"));
    assert!(args.contains(&format!("UserKnownHostsFile={}", known_hosts.display())));
    assert_eq!(
        std::fs::read_to_string(known_hosts).unwrap(),
        original,
        "doctor changed SSH trust"
    );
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

#[test]
fn owner_artifact_attach_and_reattach_reject_classification_from_a_retargeted_alias() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let doc = root.join("doc-a.md");
    let map = root.join("map-b.md");
    let alias = root.join("alias.md");
    std::fs::write(&doc, "# A generic document\n").unwrap();
    std::fs::write(&map, "# A map\nLabel: wayfinder:map\n").unwrap();
    symlink(&doc, &alias).unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let h = start_with(
        &root.join("hub"),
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
            ("TEST_ARTIFACT_CLASSIFY_ALIAS", alias.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let project = get(&h, &cookie, "/api/overview")["workstreams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == ws)
        .unwrap()["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let scope = serde_json::json!({"kind":"project","id":project});
    let raced_attach = || {
        std::fs::remove_file(&alias).unwrap();
        symlink(&doc, &alias).unwrap();
        let entered = root.join("alias.md.classify-entered");
        let release = root.join("alias.md.classify-release");
        let _ = std::fs::remove_file(&entered);
        let _ = std::fs::remove_file(&release);
        std::thread::scope(|threads| {
            let attaching=threads.spawn(||post(&h,&cookie,"/api/artifacts/attach",
                &serde_json::json!({"scope":scope,"reference":{"kind":"file","host":"local","path":alias},"group":"doc","title":"Alias document"}).to_string()));
            wait_until(
                "classification canonicalization after identity resolution",
                || entered.exists(),
            );
            assert_eq!(std::fs::canonicalize(&alias).unwrap(), doc);
            std::fs::remove_file(&alias).unwrap();
            symlink(&map, &alias).unwrap();
            std::fs::write(&release, "classification may now read B").unwrap();
            let (status, reply) = attaching.join().unwrap();
            assert_eq!(
                status, 200,
                "attachment must survive a classification race: {reply}"
            );
            assert_eq!(
                reply["artifact"]["identity"]["path"],
                doc.to_str().unwrap(),
                "identity must have resolved to A before the alias changed"
            );
            reply["artifact"].clone()
        })
    };
    let first = raced_attach();
    let id = first["id"].as_str().unwrap();
    let (status, shared) = post(
        &h,
        &cookie,
        "/api/artifacts/attach",
        &serde_json::json!({"scope":{"kind":"workstream","id":ws},"artifact_id":id}).to_string(),
    );
    assert_eq!(status, 200);
    let attachment = get(&h, &cookie, "/api/artifacts")["artifact_data"]["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["scope"] == scope)
        .unwrap()
        .clone();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!(
                "/api/attachments/{}/detach",
                attachment["id"].as_str().unwrap()
            ),
            &serde_json::json!({"revision":attachment["revision"]}).to_string()
        )
        .0,
        200
    );
    let reattached = raced_attach();
    assert_eq!(reattached["id"], first["id"]);
    let data = get(&h, &cookie, "/api/artifacts")["artifact_data"].clone();
    assert_eq!(data["artifacts"].as_array().unwrap().len(), 1);
    assert_eq!(
        data["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["active"] == true)
            .count(),
        2
    );
    let (status,matching) = post(&h,&cookie,"/api/artifacts/attach",&serde_json::json!({"scope":scope,"reference":{"kind":"file","host":"local","path":map},"group":"doc","title":"Actual map"}).to_string());
    assert_eq!(status, 200);
    assert_eq!(
        matching["artifact"]["classification"]["detected"]["artifact_type"],
        "map"
    );
    assert_eq!(
        matching["artifact"]["classification"]["detected"]["verified"],
        true
    );
    for (stage, artifact) in [
        ("initial owner attach", first),
        ("shared existing-ID attachment", shared["artifact"].clone()),
        ("owner reattach", reattached),
    ] {
        assert_eq!(
            artifact["classification"]["detected"]["artifact_type"], "doc",
            "{stage} used B's map type for document A"
        );
        assert_eq!(
            artifact["classification"]["detected"]["verified"], false,
            "{stage} falsely verified B's evidence for A"
        );
        assert_eq!(
            artifact["classification"]["detected"]["path"],
            doc.to_str().unwrap(),
            "{stage} retained mismatched source evidence"
        );
    }
}

#[test]
fn stalled_artifact_resolution_does_not_block_live_owner_requests() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let doc = root.join("stalled.md");
    std::fs::write(&doc, "fixture").unwrap();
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
            ("TEST_FS_STALL_PATH", doc.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    std::thread::scope(|scope| {
        let attaching=scope.spawn(|| post(&h,&cookie,"/api/artifacts/attach",&serde_json::json!({
            "scope":{"kind":"workstream","id":ws},"reference":{"kind":"file","host":"local","path":doc},"title":"Doc"
        }).to_string()));
        wait_until("filesystem stall to begin", || {
            root.join("stalled.md.entered").exists()
        });
        let started = Instant::now();
        get(&h, &cookie, "/api/overview");
        let elapsed = started.elapsed();
        std::fs::write(root.join("stalled.md.release"), "release").unwrap();
        let (status, reply) = attaching.join().unwrap();
        assert_eq!(status, 200, "{reply}");
        assert!(
            elapsed < Duration::from_millis(500),
            "artifact path resolution blocked live requests for {elapsed:?}"
        );
    });
}

#[test]
fn one_github_sync_has_a_deadline_and_retains_watch_diagnostics() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fixture = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            {
                use std::io::BufRead;
                let mut reader = std::io::BufReader::new(&mut stream);
                let mut total = 0;
                loop {
                    let mut line = String::new();
                    let read = reader.read_line(&mut line).unwrap();
                    assert!(read > 0, "fixture request ended before its headers");
                    total += read;
                    assert!(total <= 65536, "fixture request headers too large");
                    if line == "\r\n" {
                        break;
                    }
                }
            }
            stream.set_nonblocking(true).unwrap();
            let until = Instant::now() + Duration::from_secs(14);
            while Instant::now() < until {
                match stream.peek(&mut [0]) {
                    Ok(0) => return,
                    Err(e) if e.kind() != std::io::ErrorKind::WouldBlock => return,
                    _ => {}
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            stream.set_nonblocking(false).unwrap();
            let _=stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]");
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    for repo in ["example/a", "example/b"] {
        store.watch_repository(&p.id, repo, "owner", true).unwrap();
    }
    drop(store);
    let h = start_with(dir.path(), "demo", &[("DROVER_GITHUB_API_BASE", &base)]);
    let cookie = login(&h);
    let start = Instant::now();
    let response = post(&h, &cookie, "/api/github/refresh", "{}");
    let elapsed = start.elapsed();
    fixture.join().unwrap();
    assert_eq!(
        response.0, 400,
        "a sync exceeding its budget must report the deadline"
    );
    assert!(
        elapsed < Duration::from_secs(24),
        "sync monopolized observation for {elapsed:?}"
    );
    for watch in get(&h, &cookie, "/api/artifacts")["artifact_data"]["watches"]
        .as_array()
        .unwrap()
    {
        assert_eq!(watch["health_code"], "timeout");
        assert_eq!(watch["error"], "GitHub did not respond in time");
    }
}

#[test]
fn loopback_github_fixtures_bypass_ambient_proxies() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fixture = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut request = [0; 4096];
                    let _ = stream.read(&mut request).unwrap();
                    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]").unwrap();
                    return true;
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(_) => return false,
            }
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    store
        .watch_repository(&p.id, "example/repo", "owner", true)
        .unwrap();
    drop(store);
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_GITHUB_API_BASE", &base),
            ("HTTP_PROXY", "http://127.0.0.1:9"),
            ("HTTPS_PROXY", "http://127.0.0.1:9"),
            ("ALL_PROXY", "http://127.0.0.1:9"),
            ("http_proxy", "http://127.0.0.1:9"),
            ("https_proxy", "http://127.0.0.1:9"),
            ("all_proxy", "http://127.0.0.1:9"),
            ("NO_PROXY", ""),
            ("no_proxy", ""),
        ],
    );
    let cookie = login(&h);
    assert_eq!(post(&h, &cookie, "/api/github/refresh", "{}").0, 200);
    let watch = get(&h, &cookie, "/api/artifacts")["artifact_data"]["watches"][0].clone();
    let observed = fixture.join().unwrap();
    assert!(
        watch["error"].is_null(),
        "loopback request used ambient proxy: {watch}"
    );
    assert!(observed, "isolated API fixture did not receive the request");
}

/// Synthetic loopback GitHub: serves the raw response currently selected, or
/// drops the connection when it is empty. `{RESET}` becomes a reset at the next second.
fn github_health_fixture() -> (
    String,
    std::sync::Arc<std::sync::Mutex<String>>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mode = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (served, halt) = (mode.clone(), stop.clone());
    std::thread::spawn(move || {
        while !halt.load(std::sync::atomic::Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut request = [0; 4096];
                    let _ = stream.read(&mut request);
                    let reset = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_secs()
                        + 1;
                    let raw = served
                        .lock()
                        .unwrap()
                        .replace("{RESET}", &reset.to_string());
                    if !raw.is_empty() {
                        let _ = stream.write_all(raw.as_bytes());
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    });
    (base, mode, stop)
}

fn github_response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Synthetic proof: typed failure and recovery per state, no credential configured.
#[test]
fn github_watch_health_reports_fixed_codes_and_ledger_transitions_only() {
    let (base, mode, stop) = github_health_fixture();
    let secret = "RAW_BODY_SECRET";
    let body = format!(r#"{{"message":"{secret}"}}"#);
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("P").unwrap();
    drop(store);
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_GITHUB_API_BASE", &base),
            ("DROVER_GITHUB_MIN_REFRESH_MS", "0"),
        ],
    );
    let cookie = login(&h);
    let watch = |h: &Hub, cookie: &str| {
        get(h, cookie, "/api/artifacts")["artifact_data"]["watches"][0].clone()
    };
    // Adding a watch makes the check automatically and shows it on the new card.
    *mode.lock().unwrap() = github_response("404 Not Found", "", &body);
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
    let card = wait_for_health(&h, &cookie, "no_credential");
    assert_eq!(card["credential_configured"], false);
    assert_eq!(
        card["error"],
        "No GitHub credential is configured for this repository owner"
    );
    let states: [(&str, String, &str); 8] = [
        (
            "401",
            github_response("401 Unauthorized", "", &body),
            "no_credential",
        ),
        (
            "403",
            github_response("403 Forbidden", "", &body),
            "no_credential",
        ),
        (
            "rate limit",
            github_response(
                "403 Forbidden",
                "X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: {RESET}\r\n",
                &body,
            ),
            "rate_limited",
        ),
        (
            "429",
            github_response(
                "429 Too Many Requests",
                "X-RateLimit-Reset: {RESET}\r\n",
                &body,
            ),
            "rate_limited",
        ),
        (
            "500",
            github_response("500 Internal Server Error", "", &body),
            "transport",
        ),
        ("dropped", String::new(), "transport"),
        (
            "moved",
            github_response(
                "302 Found",
                "Location: https://elsewhere.example/\r\n",
                &body,
            ),
            "moved",
        ),
        (
            "404",
            github_response("404 Not Found", "", &body),
            "no_credential",
        ),
    ];
    let mut expected = vec!["no_credential".to_string()];
    let mut current = Some("no_credential");
    for (name, raw, code) in states {
        *mode.lock().unwrap() = raw;
        assert_eq!(
            post(&h, &cookie, "/api/github/refresh", "{}").0,
            200,
            "{name}"
        );
        let card = watch(&h, &cookie);
        assert_eq!(card["health_code"], code, "{name}: {card}");
        assert!(!card.to_string().contains(secret), "{name}: {card}");
        // Steady failure writes no further ledger event.
        assert_eq!(post(&h, &cookie, "/api/github/refresh", "{}").0, 200);
        // Recovery clears the health failure on the next refresh.
        std::thread::sleep(Duration::from_millis(2500));
        *mode.lock().unwrap() = github_response("200 OK", "", "[]");
        assert_eq!(post(&h, &cookie, "/api/github/refresh", "{}").0, 200);
        let card = watch(&h, &cookie);
        assert!(card["health_code"].is_null(), "{name} recovery: {card}");
        assert!(card["error"].is_null(), "{name} recovery: {card}");
        if current != Some(code) {
            expected.push(code.to_string());
        }
        expected.push("ok".into());
        current = None;
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let data = get(&h, &cookie, "/api/artifacts");
    assert!(
        data["artifact_data"]["attention"]
            .as_array()
            .unwrap()
            .is_empty(),
        "a persistent failure must stay card-only"
    );
    let ledger = get(&h, &cookie, "/api/ledger");
    let outcomes: Vec<String> = ledger["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "github_watch_health")
        .map(|e| e["outcome"].as_str().unwrap().to_string())
        .collect();
    assert!(!ledger.to_string().contains(secret));
    assert_eq!(
        outcomes, expected,
        "ledger must hold health transitions only: {ledger}"
    );
}

fn counting_github(
    delay_ms: u64,
    status: &'static str,
) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let counted = counted.clone();
            std::thread::spawn(move || {
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = [0; 4096];
                let _ = stream.read(&mut request);
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(delay_ms));
                let _ = stream.write_all(github_response(status, "", "[]").as_bytes());
            });
        }
    });
    (base, hits)
}

fn wait_for_health(h: &Hub, cookie: &str, code: &str) -> serde_json::Value {
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        let card = get(h, cookie, "/api/artifacts")["artifact_data"]["watches"][0].clone();
        if card["health_code"] == code {
            return card;
        }
        assert!(Instant::now() < until, "health never became {code}: {card}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Synthetic proof: a slow GitHub never blocks the add reply, and the result lands later.
#[test]
fn adding_a_watch_never_waits_for_a_slow_github() {
    let (base, _hits) = counting_github(2500, "404 Not Found");
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("P").unwrap();
    drop(store);
    let h = start_with(dir.path(), "demo", &[("DROVER_GITHUB_API_BASE", &base)]);
    let cookie = login(&h);
    let started = Instant::now();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/projects/{}/github/watches", project.id),
            r#"{"repository":"example/repo","owner_login":"owner","enabled":true}"#
        )
        .0,
        200
    );
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "add waited for GitHub: {:?}",
        started.elapsed()
    );
    wait_for_health(&h, &cookie, "no_credential");
}

/// Synthetic proof: repeated adds are throttled per repository, and a manual refresh
/// pressed too quickly on a failing watch returns the current state without another request.
#[test]
fn repeat_adds_and_quick_refreshes_do_not_hammer_github() {
    let (base, hits) = counting_github(0, "404 Not Found");
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("P").unwrap();
    drop(store);
    let h = start_with(dir.path(), "demo", &[("DROVER_GITHUB_API_BASE", &base)]);
    let cookie = login(&h);
    let path = format!("/api/projects/{}/github/watches", project.id);
    let add = r#"{"repository":"example/repo","owner_login":"owner","enabled":true}"#;
    let remove = r#"{"repository":"example/repo","owner_login":"owner","enabled":false}"#;
    for _ in 0..3 {
        assert_eq!(post(&h, &cookie, &path, add).0, 200);
        assert_eq!(post(&h, &cookie, &path, remove).0, 200);
    }
    assert_eq!(post(&h, &cookie, &path, add).0, 200);
    // The request is made in the background; a loaded runner can take well over a second.
    let waited = Instant::now();
    while hits.load(std::sync::atomic::Ordering::SeqCst) == 0
        && waited.elapsed() < Duration::from_secs(15)
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "an add loop must make one request"
    );
    for _ in 0..4 {
        assert_eq!(post(&h, &cookie, "/api/github/refresh", "{}").0, 200);
    }
    // One refresh lists pulls once; the rest return current state.
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[test]
fn github_configuration_failures_are_visible_on_every_watch() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens.json");
    std::fs::write(&tokens, r#"{"example":"PRIVATE_TOKEN_MUST_NOT_APPEAR"}"#).unwrap();
    std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(0o644)).unwrap();
    let state = dir.path().join("hub");
    std::fs::create_dir(&state).unwrap();
    let mut store = open_store(&state);
    let p = store.create_project("P").unwrap();
    for repo in ["example/a", "example/b"] {
        store.watch_repository(&p.id, repo, "owner", true).unwrap();
    }
    drop(store);
    let h = start_with(
        &state,
        "demo",
        &[("DROVER_GITHUB_TOKENS_FILE", tokens.to_str().unwrap())],
    );
    let cookie = login(&h);
    assert_eq!(post(&h, &cookie, "/api/github/refresh", "{}").0, 400);
    let data = get(&h, &cookie, "/api/artifacts");
    for watch in data["artifact_data"]["watches"].as_array().unwrap() {
        let error = watch["error"]
            .as_str()
            .expect("watch hid the configuration failure");
        assert_eq!(watch["health_code"], "config_error");
        assert_eq!(error, "GitHub credential configuration is invalid");
        assert!(!error.contains("PRIVATE_TOKEN"));
        assert!(watch["last_sync_ms"].is_u64());
    }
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

#[cfg(test)]
mod settings_targets {
    use super::*;
    use drover::herdr::{HerdrBackend, HerdrTarget};

    fn fixture(dir: &std::path::Path, legacy_core: bool) -> (String, String, serde_json::Value) {
        let path = state_file(dir);
        let mut store = drover::state::Store::open(&path).unwrap();
        let project = store.create_project("Recorded project").unwrap();
        let workstream = store
            .create_workstream(&project.id, "Historical run")
            .unwrap();
        let run = store
            .create_run(&workstream.id, "codex", "/tmp", "historical")
            .unwrap();
        store
            .update_run(&run.id, |r| r.status = drover::state::RunStatus::Failed)
            .unwrap();
        let mut data = store.data.clone();
        drop(store);
        if legacy_core {
            data.local_herdr_target = Some(HerdrTarget {
                backend: HerdrBackend::Core,
                session: "legacy-core".into(),
                socket: None,
                machine: None,
            });
            std::fs::write(&path, serde_json::to_vec_pretty(&data).unwrap()).unwrap();
        }
        (
            workstream.id,
            run.id,
            serde_json::to_value(run.herdr_target).unwrap(),
        )
    }
    fn save(
        h: &Hub,
        cookie: &str,
        change: impl FnOnce(&mut serde_json::Value),
    ) -> serde_json::Value {
        let view = get(h, cookie, "/api/settings")["settings"].clone();
        let mut config = view["stored"].clone();
        change(&mut config);
        let (status, result) = post(
            h,
            cookie,
            "/api/settings",
            &serde_json::json!({"revision":view["revision"],"config":config}).to_string(),
        );
        assert_eq!(status, 200, "{result}");
        result["settings"].clone()
    }
    fn automatic(view: &serde_json::Value) {
        assert!(view["stored"]["local_target"].is_null());
        assert_eq!(view["stored"]["local_target_selected"], true);
        assert_eq!(view["resolved_targets"]["local"]["backend"], "tui");
        assert_eq!(view["resolved_targets"]["local"]["session"], "demo");
    }
    #[test]
    fn clearing_a_local_core_selector_survives_restart_after_an_intervening_state_write() {
        let dir = tempfile::tempdir().unwrap();
        let (workstream, run, pin) = fixture(dir.path(), false);
        let h = start_bin(dir.path(), "demo", "/usr/bin/false", &[]);
        let cookie = login(&h);
        let core = save(
            &h,
            &cookie,
            |c| c["local_target"] = serde_json::json!({"backend":"core","session":"unsupported","socket":null,"machine":null}),
        );
        assert_eq!(core["resolved_targets"]["local"]["backend"], "core");
        assert_eq!(
            post(
                &h,
                &cookie,
                "/api/projects",
                r#"{"name":"Force durable Core state"}"#
            )
            .0,
            200
        );
        let durable: serde_json::Value =
            serde_json::from_slice(&std::fs::read(state_file(dir.path())).unwrap()).unwrap();
        assert_eq!(durable["local_herdr_target"]["backend"], "core");
        automatic(&save(&h, &cookie, |c| {
            c["local_target"] = serde_json::Value::Null;
            c.as_object_mut().unwrap().remove("local_target_selected");
        }));
        assert_eq!(run_view(&h, &cookie, &run)["herdr_target"], pin);
        drop(h);
        let h = start_bin(dir.path(), "demo", "/usr/bin/false", &[]);
        let cookie = login(&h);
        automatic(&get(&h, &cookie, "/api/settings")["settings"]);
        assert_eq!(run_view(&h, &cookie, &run)["herdr_target"], pin);
        // No actual agent can start through /usr/bin/false. Admission itself
        // proves Automatic no longer falls back to the stale unsupported Core.
        let (status, result) = post(
            &h,
            &cookie,
            &format!("/api/workstreams/{workstream}/runs"),
            r#"{"cwd":"/tmp","cli":"codex"}"#,
        );
        assert_eq!(status, 200, "{result}");
        assert_eq!(result["run"]["herdr_target"]["backend"], "tui");
    }
    #[test]
    fn unrelated_saves_preserve_legacy_core_but_explicit_automatic_replaces_it_durably() {
        let dir = tempfile::tempdir().unwrap();
        let (_, run, pin) = fixture(dir.path(), true);
        let h = start_bin(dir.path(), "demo", "/usr/bin/false", &[]);
        let cookie = login(&h);
        let untouched = save(&h, &cookie, |c| {
            c["defaults"]["agent_kind"] = "research".into()
        });
        assert!(untouched["stored"]["local_target"].is_null());
        assert_eq!(untouched["stored"]["local_target_selected"], false);
        assert_eq!(
            untouched["resolved_targets"]["local"]["session"],
            "legacy-core"
        );
        drop(h);
        let h = start_bin(dir.path(), "demo", "/usr/bin/false", &[]);
        let cookie = login(&h);
        let view = get(&h, &cookie, "/api/settings")["settings"].clone();
        assert_eq!(view["resolved_targets"]["local"]["session"], "legacy-core");
        automatic(&save(&h, &cookie, |c| {
            assert!(c["local_target"].is_null());
            c["local_target_selected"] = true.into();
        }));
        assert_eq!(run_view(&h, &cookie, &run)["herdr_target"], pin);
        drop(h);
        let h = start_bin(dir.path(), "demo", "/usr/bin/false", &[]);
        let cookie = login(&h);
        automatic(&get(&h, &cookie, "/api/settings")["settings"]);
        assert_eq!(run_view(&h, &cookie, &run)["herdr_target"], pin);
    }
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
    let (status, body) = post(&h, &cookie, "/api/runs/stale/archive", r#"{"anyway":true}"#);
    assert_ne!(status, 200, "plain archive refuses: {body}");
    let (status, body) = post(
        &h,
        &cookie,
        "/api/runs/stale/archive",
        r#"{"unverified_ack":true}"#,
    );
    assert_eq!(
        status, 400,
        "the acknowledgement does not silently drop anyway: {body}"
    );
    let (status, body) = post(
        &h,
        &cookie,
        "/api/scopes/lifecycle",
        r#"{"scope":{"kind":"workstream","id":"w"},"archived":false,"unverified_ack":true}"#,
    );
    assert_eq!(status, 400, "{body}");
    let (status, body) = post(
        &h,
        &cookie,
        "/api/runs/stale/archive",
        r#"{"anyway":true,"unverified_ack":true}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body["run"]["archived_ms"].is_number(), "{body}");
    let (status, body) = post(
        &h,
        &cookie,
        "/api/scopes/lifecycle",
        r#"{"scope":{"kind":"workstream","id":"w"},"archived":true,"anyway":true,"unverified_ack":true}"#,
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
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let got = states(dir);
            if got == want {
                return;
            }
            assert!(Instant::now() < deadline, "wanted {want:?}, got {got:?}");
            std::thread::sleep(Duration::from_millis(200));
        }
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

// ---- Owned local Markview sessions (R07) ----
// SYNTHETIC: a stand-in `markview` (python3) that mimics the observed command line,
// daemon launch, argv, `Review:` stdout and gate exit codes. The `real_markview_*`
// test below uses the installed binary instead and is labeled real.
const FAKE_MARKVIEW: &str = r##"#!/usr/bin/env python3
import os, socket, subprocess, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[1:]
def read(name):
    try:
        return open(os.path.join(HERE, name)).read().strip()
    except OSError:
        return ''
FLAGS = "--serve --annotate --daemon --review --annotations --recurse --port --no-open --gate"
if args[:1] == ['--help']:
    print("Usage: markview " + ("--serve --review --port" if read('mode') == 'old' else FLAGS))
    sys.exit(0)
port = int(args[args.index('--port') + 1]) if '--port' in args else 7878
target = args[-1]
if '--annotations' in args:
    print(read('annotations') or 'No open annotations in the reviewed collection.')
    sys.exit(0)
def outside():
    if os.path.isdir(target):
        root = os.path.realpath(target)
        for d, _, files in os.walk(target):
            for f in files:
                p = os.path.join(d, f)
                if os.path.islink(p) and not os.path.realpath(p).startswith(root + os.sep):
                    return 'served document resolves outside root: ' + os.path.relpath(p, target)
if '--daemon' in args:
    rest = [a for a in args if a != '--daemon']
    child = subprocess.Popen([sys.executable, os.path.abspath(__file__)] + rest, start_new_session=True,
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(100):
        time.sleep(0.05)
        if child.poll() is not None:
            break
        try:
            socket.create_connection(('127.0.0.1', port), 0.2).close()
            print('markview: serving in background (pid %d) at http://localhost:%d' % (child.pid, port))
            sys.exit(0)
        except OSError:
            pass
    sys.stderr.write('markview: background server for port %d exited before it started serving\n' % port)
    sys.exit(1)
reason = outside()
if reason:
    open('.markview-serve-%d.log' % port, 'w').write('markview: ' + reason + '\n')
    sys.exit(1)
server = socket.socket()
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(('127.0.0.1', port))
server.listen(8)
server.settimeout(0.1)
stop = time.time() + 180
while time.time() < stop:
    if '--review' in args:
        verdict = read('verdict')
        if verdict == 'approved':
            print('Review: approved (0 open comments in 0 documents)'); sys.stdout.flush(); sys.exit(0)
        if verdict == 'changes':
            print('Review: changes requested (1 open comment in 1 document)'); sys.stdout.flush(); sys.exit(2)
        if verdict == 'gate2':
            sys.exit(2)
        if verdict == 'none':
            sys.exit(1)
    try:
        conn, _ = server.accept()
        conn.recv(1024)
        conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok')
        conn.close()
    except OSError:
        pass
"##;

struct MarkviewFixture {
    dir: tempfile::TempDir,
}

impl MarkviewFixture {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("markview");
        std::fs::write(&bin, FAKE_MARKVIEW).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { dir }
    }
    fn bin(&self) -> String {
        self.dir
            .path()
            .join("markview")
            .to_string_lossy()
            .into_owned()
    }
    fn set(&self, name: &str, value: &str) {
        std::fs::write(self.dir.path().join(name), value).unwrap();
    }
}

fn markview_pid(state_dir: &std::path::Path, id: &serde_json::Value) -> u64 {
    let state = json(&std::fs::read_to_string(state_file(state_dir)).unwrap());
    state["artifact_data"]["markview"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == *id)
        .unwrap_or_else(|| panic!("no recorded session {id}"))["pid"]
        .as_u64()
        .unwrap()
}

/// Stops every Markview this test started, verifying PID start time and argv first, even
/// when an assertion failed. It never signals a process it cannot verify as its own.
struct SessionReaper(std::path::PathBuf);

impl Drop for SessionReaper {
    fn drop(&mut self) {
        let Ok(text) = std::fs::read_to_string(state_file(&self.0)) else {
            return;
        };
        let state = json(&text);
        for session in state["artifact_data"]["markview"]["sessions"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Ok(session) =
                serde_json::from_value::<drover::artifacts::MarkviewSession>(session.clone())
            {
                if session.running() {
                    let _ = drover::artifacts::stop_markview_process(&session);
                }
            }
        }
    }
}

fn markview_port_open(port: u64) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port as u16)),
        Duration::from_millis(300),
    )
    .is_ok()
}

fn markview_args(pid: u64) -> String {
    let out = Command::new("ps")
        .args(["-o", "args=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Attach a local file or directory to a fresh project; returns (project, artifact).
fn attach_local(h: &Hub, cookie: &str, path: &std::path::Path) -> (String, String) {
    let (_, project) = post(h, cookie, "/api/projects", r#"{"name":"Markview"}"#);
    let project_id = project["project"]["id"].as_str().unwrap().to_string();
    let body = serde_json::json!({"scope":{"kind":"project","id":project_id},"reference":{"kind":"file","host":"local","path":path},"group":"doc"}).to_string();
    let (status, attached) = post(h, cookie, "/api/artifacts/attach", &body);
    assert_eq!(status, 200, "{attached}");
    let id = attached["artifact"]["id"].as_str().unwrap().to_string();
    (project_id, id)
}

fn open_markview(h: &Hub, cookie: &str, artifact: &str, review: bool) -> (u16, serde_json::Value) {
    post(
        h,
        cookie,
        &format!("/api/artifacts/{artifact}/markview"),
        &format!(r#"{{"review":{review}}}"#),
    )
}

fn markview_data(h: &Hub, cookie: &str) -> serde_json::Value {
    get(h, cookie, "/api/artifacts")["artifact_data"]["markview"].clone()
}

fn stop_markview(h: &Hub, cookie: &str, session: &str) -> (u16, serde_json::Value) {
    post(h, cookie, &format!("/api/markview/{session}/stop"), "{}")
}

#[test]
fn synthetic_markview_sessions_open_reuse_record_comments_and_stop_verified() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("design.md"), "# Design\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("design.md"));
    let (status, opened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{opened}");
    let session = &opened["session"];
    let (port, pid) = (
        session["port"].as_u64().unwrap(),
        markview_pid(dir.path(), &session["id"]),
    );
    assert_eq!(opened["reused"], false);
    assert_eq!(opened["url"], format!("http://127.0.0.1:{port}/"));
    assert_eq!(session["root"], docs.to_string_lossy().as_ref());
    assert_eq!(session["annotate"], true);
    assert!(
        docs.join(".markview").is_dir(),
        "Drover creates .markview at the root"
    );
    assert!(session["notice"]
        .as_str()
        .unwrap()
        .contains("never deletes"));
    assert!(markview_port_open(port));
    let args = markview_args(pid);
    assert!(
        args.contains("--serve") && args.contains("--annotate") && !args.contains("--recurse"),
        "{args}"
    );
    assert!(
        args.contains(docs.join("design.md").to_str().unwrap()),
        "{args}"
    );
    assert!(args.contains(&format!("--port {port}")), "{args}");
    // Reopen reuses the verified session.
    let (_, again) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(
        (
            again["reused"].clone(),
            serde_json::Value::from(markview_pid(dir.path(), &again["session"]["id"]))
        ),
        (true.into(), pid.into())
    );
    assert_eq!(
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Drover never reaches into Markview's own state or token.
    assert!(!serde_json::to_string(&markview_data(&h, &cookie))
        .unwrap()
        .to_lowercase()
        .contains("token"));
    let id = session["id"].as_str().unwrap();
    let (status, stopped) = stop_markview(&h, &cookie, id);
    assert_eq!(status, 200, "{stopped}");
    wait_for_state("the listener to close", Duration::from_secs(5), || {
        !markview_port_open(port)
    });
    assert_eq!(markview_args(pid), "", "the verified process is gone");
    let data = markview_data(&h, &cookie);
    assert_eq!(data["sessions"].as_array().map_or(0, Vec::len), 0);
    assert!(
        docs.join(".markview").is_dir(),
        "a created .markview is never deleted"
    );
    assert_eq!(
        data["created_dirs"][0],
        docs.to_string_lossy().as_ref(),
        "creation stays recorded"
    );
    // A reopen starts a new session and does not claim to have created the directory again.
    let (_, fresh) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(fresh["reused"], false);
    assert!(!fresh["session"]["notice"].as_str().unwrap_or("").is_empty());
    stop_markview(&h, &cookie, fresh["session"]["id"].as_str().unwrap());
}

#[test]
fn synthetic_markview_reports_actionable_source_dependency_and_boundary_failures() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let base = std::fs::canonicalize(work.path()).unwrap();
    let docs = base.join("docs");
    std::fs::create_dir_all(docs.join("sub")).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    std::fs::write(docs.join("sub/b.md"), "# B\n").unwrap();
    std::fs::create_dir_all(base.join("outside")).unwrap();
    std::fs::write(base.join("outside/secret.md"), "# S\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    // A collection: the attached directory is the root and opens recursively.
    let (project, collection) = attach_local(&h, &cookie, &docs);
    let (status, opened) = open_markview(&h, &cookie, &collection, false);
    assert_eq!(status, 200, "{opened}");
    assert!(
        markview_args(markview_pid(dir.path(), &opened["session"]["id"])).contains("--recurse")
    );
    assert_eq!(opened["session"]["collection"], true);
    stop_markview(&h, &cookie, opened["session"]["id"].as_str().unwrap());
    // Markview's own refusal to follow a link out of the root is reported, not hidden.
    std::os::unix::fs::symlink(base.join("outside/secret.md"), docs.join("escape.md")).unwrap();
    let (status, refused) = open_markview(&h, &cookie, &collection, false);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("resolves outside root: escape.md"),
        "{refused}"
    );
    assert_eq!(
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .map_or(0, Vec::len),
        0
    );
    std::fs::remove_file(docs.join("escape.md")).unwrap();
    // Missing source.
    let (_, single) = {
        let body = serde_json::json!({"scope":{"kind":"project","id":project},"reference":{"kind":"file","host":"local","path":docs.join("a.md")},"group":"doc"}).to_string();
        let (_, v) = post(&h, &cookie, "/api/artifacts/attach", &body);
        (
            project.clone(),
            v["artifact"]["id"].as_str().unwrap().to_string(),
        )
    };
    std::fs::remove_file(docs.join("a.md")).unwrap();
    let (status, gone) = open_markview(&h, &cookie, &single, false);
    assert_eq!(status, 400);
    assert!(
        gone["error"].as_str().unwrap().contains("Source missing"),
        "{gone}"
    );
    assert!(gone["error"].as_str().unwrap().contains("detach"), "{gone}");
    // Changed source: the attached path becomes a link that leaves the root.
    std::os::unix::fs::symlink(base.join("outside/secret.md"), docs.join("a.md")).unwrap();
    let (status, changed) = open_markview(&h, &cookie, &single, false);
    assert_eq!(status, 400);
    assert!(
        changed["error"]
            .as_str()
            .unwrap()
            .contains("Source changed"),
        "{changed}"
    );
    // Missing and too-old Markview.
    tools.set("mode", "old");
    let (status, old) = open_markview(&h, &cookie, &collection, false);
    assert_eq!(status, 400);
    assert!(
        old["error"]
            .as_str()
            .unwrap()
            .contains("Markview missing or too old"),
        "{old}"
    );
    std::fs::remove_file(tools.dir.path().join("markview")).unwrap();
    let (status, missing) = open_markview(&h, &cookie, &collection, false);
    assert_eq!(status, 400);
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("Markview missing or too old"),
        "{missing}"
    );
    // Remote hosts and URLs are not opened here.
    let body = serde_json::json!({"scope":{"kind":"project","id":project},"reference":{"kind":"url","url":"https://example.test/x.md"},"group":"link"}).to_string();
    let (_, url) = post(&h, &cookie, "/api/artifacts/attach", &body);
    let (status, refused) =
        open_markview(&h, &cookie, url["artifact"]["id"].as_str().unwrap(), false);
    assert_eq!(status, 400);
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("URL artifacts keep their links"),
        "{refused}"
    );
}

#[test]
fn synthetic_markview_falls_back_to_a_read_only_session_and_says_so() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let locked = ReadOnlyDirectory::new(&docs);
    let (status, opened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{opened}");
    let session = &opened["session"];
    assert_eq!(
        (session["read_only"].clone(), session["annotate"].clone()),
        (true.into(), false.into())
    );
    assert!(
        session["notice"]
            .as_str()
            .unwrap()
            .contains("Read-only session"),
        "{opened}"
    );
    let args = markview_args(markview_pid(dir.path(), &session["id"]));
    assert!(
        args.contains("--serve") && !args.contains("--annotate"),
        "{args}"
    );
    assert!(!docs.join(".markview").exists());
    assert_eq!(
        markview_data(&h, &cookie)["created_dirs"]
            .as_array()
            .map_or(0, Vec::len),
        0
    );
    // A review needs to save comments, so it refuses instead of silently losing them.
    let (status, review) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(status, 400);
    assert!(
        review["error"]
            .as_str()
            .unwrap()
            .contains("Review needs to save comments"),
        "{review}"
    );
    stop_markview(&h, &cookie, session["id"].as_str().unwrap());
    drop(locked);
}

#[test]
fn synthetic_markview_idle_sessions_stop_and_reopen() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    // The 30-minute default is overridden only so the sweep can be observed.
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("DROVER_MARKVIEW_IDLE_SECS", "1"),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (_, opened) = open_markview(&h, &cookie, &artifact, false);
    let (port, pid) = (
        opened["session"]["port"].as_u64().unwrap(),
        markview_pid(dir.path(), &opened["session"]["id"]),
    );
    wait_for_state(
        "the idle sweep to stop the session",
        Duration::from_secs(20),
        || {
            !markview_port_open(port)
                && markview_data(&h, &cookie)["sessions"]
                    .as_array()
                    .is_none_or(|s| s.is_empty())
        },
    );
    assert_eq!(markview_args(pid), "");
    let (status, reopened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{reopened}");
    assert_eq!(reopened["reused"], false);
    stop_markview(&h, &cookie, reopened["session"]["id"].as_str().unwrap());
    assert_eq!(MARKVIEW_IDLE_DEFAULT_MINUTES, 30);
}

const MARKVIEW_IDLE_DEFAULT_MINUTES: u64 = drover::artifacts::MARKVIEW_IDLE_MS / 60_000;

#[test]
fn synthetic_markview_review_verdicts_use_stdout_then_exit_code_then_annotations() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    tools.set("annotations", "a.md:3 please fix this");
    for (control, outcome, source) in [
        ("approved", "approved", "review_stdout"),
        ("changes", "changes_requested", "review_stdout"),
        ("gate2", "changes_requested", "exit_code"),
        ("none", "no_verdict", "annotations"),
    ] {
        tools.set("verdict", "");
        let (status, opened) = open_markview(&h, &cookie, &artifact, true);
        assert_eq!(status, 200, "{opened}");
        let session = &opened["session"];
        assert_eq!(session["kind"], "review");
        let args = markview_args(markview_pid(dir.path(), &session["id"]));
        assert!(
            args.contains("--review") && args.contains("--gate") && args.contains("--no-open"),
            "{args}"
        );
        let id = session["id"].as_str().unwrap().to_string();
        tools.set("verdict", control);
        wait_for_state("the review verdict", Duration::from_secs(15), || {
            markview_data(&h, &cookie)["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["id"] == id.as_str() && s["verdict"].is_object())
        });
        let data = markview_data(&h, &cookie);
        let finished = data["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id.as_str())
            .unwrap();
        assert_eq!(
            (
                finished["verdict"]["outcome"].as_str(),
                finished["verdict"]["source"].as_str()
            ),
            (Some(outcome), Some(source)),
            "{control}"
        );
        assert!(finished["ended_ms"].is_u64());
        if control == "none" {
            assert!(finished["verdict"]["detail"]
                .as_str()
                .unwrap()
                .contains("please fix this"));
        }
    }
}

// REAL: the installed `markview` binary, real processes and loopback HTTP. Skips (printing why)
// when Markview is not installed. It never touches the owner's Markview sessions or ports.
#[test]
fn real_markview_serves_a_collection_with_a_drover_owned_comment_store_and_stops_it() {
    let Some(bin) = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|p| p.join("markview"))
            .find(|p| p.is_file())
    }) else {
        eprintln!("SKIPPED real Markview proof: markview is not on PATH");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(docs.join("sub")).unwrap();
    std::fs::write(docs.join("a.md"), "# Real A\n").unwrap();
    std::fs::write(docs.join("sub/b.md"), "# Real B\n").unwrap();
    // Real Markview gets a throwaway HOME so it can never touch the owner's state.
    let home = work.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", bin.to_str().unwrap()),
            ("HOME", home.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs);
    let (status, opened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{opened}");
    let (port, pid) = (
        opened["session"]["port"].as_u64().unwrap(),
        markview_pid(dir.path(), &opened["session"]["id"]),
    );
    // Markview has no bind flag; verify what it actually listens on (lsof when present).
    if let Ok(out) = Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN"])
        .output()
    {
        let listing = String::from_utf8_lossy(&out.stdout).to_string();
        if !listing.is_empty() {
            assert!(
                listing.contains(&format!("127.0.0.1:{port}"))
                    && !listing.contains(&format!("*:{port}")),
                "real Markview must listen on loopback only: {listing}"
            );
        }
    }
    assert!(drover::artifacts::listener_is_loopback_only(port as u16));
    let (code, _, page) = req(
        port as u16,
        "GET",
        "/sub/b.md",
        &format!("127.0.0.1:{port}"),
        None,
        None,
    );
    assert_eq!(code, 200);
    assert!(
        page.contains("Real B"),
        "real Markview served the nested document"
    );
    let args = markview_args(pid);
    assert!(
        args.contains("--serve") && args.contains("--recurse") && args.contains("--annotate"),
        "{args}"
    );
    assert!(docs.join(".markview").is_dir());
    let (_, again) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(again["reused"], true);
    let (status, stopped) = stop_markview(&h, &cookie, opened["session"]["id"].as_str().unwrap());
    assert_eq!(status, 200, "{stopped}");
    wait_for_state("the real listener to close", Duration::from_secs(5), || {
        !markview_port_open(port)
    });
    assert_eq!(markview_args(pid), "");
    assert!(docs.join(".markview").is_dir());
    // A real `--review --gate`: submit the verdict through Markview's own page protocol.
    let (status, review) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(status, 200, "{review}");
    let (port, id) = (
        review["session"]["port"].as_u64().unwrap(),
        review["session"]["id"].as_str().unwrap().to_string(),
    );
    let host = format!("127.0.0.1:{port}");
    let (_, _, page) = req(port as u16, "GET", "/a.md", &host, None, None);
    let between = |text: &str, start: &str, end: &str| {
        let from = text
            .find(start)
            .unwrap_or_else(|| panic!("no {start} in page"))
            + start.len();
        text[from..from + text[from..].find(end).unwrap()].to_string()
    };
    let token = between(&page, "token = \"", "\"");
    let source = between(&page, "data-source-revision=\"", "\"");
    let (_, _, summary) = req(port as u16, "GET", "/_markview/review", &host, None, None);
    let revision = json(&summary)["review_revision"]
        .as_str()
        .unwrap()
        .to_string();
    let form = format!(
        "op=finish&verdict=approved&review_revision={revision}&doc=/a.md&source_revision={source}"
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port as u16)).unwrap();
    write!(stream, "POST /_markview/review HTTP/1.1\r\nHost: {host}\r\nX-Markview-Token: {token}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{form}", form.len()).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.contains("200"), "{reply}");
    wait_for_state("the real review verdict", Duration::from_secs(15), || {
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id.as_str() && s["verdict"].is_object())
    });
    let finished = markview_data(&h, &cookie)["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(
        (
            finished["verdict"]["outcome"].as_str(),
            finished["verdict"]["source"].as_str()
        ),
        (Some("approved"), Some("review_stdout"))
    );
}

#[test]
fn synthetic_markview_never_idle_stops_a_review_that_is_still_waiting() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("DROVER_MARKVIEW_IDLE_SECS", "1"),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (status, opened) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(status, 200, "{opened}");
    let (port, id) = (
        opened["session"]["port"].as_u64().unwrap(),
        opened["session"]["id"].as_str().unwrap().to_string(),
    );
    std::thread::sleep(Duration::from_secs(12));
    assert!(
        markview_port_open(port),
        "a review waiting for a person survives the idle timeout"
    );
    tools.set("verdict", "approved");
    wait_for_state("the verdict", Duration::from_secs(15), || {
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id.as_str() && s["verdict"]["outcome"] == "approved")
    });
}

#[test]
fn synthetic_markview_concurrent_opens_share_one_session() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let port = h.port;
    let results: Vec<_> = (0..2)
        .map(|_| {
            let (cookie, artifact) = (cookie.clone(), artifact.clone());
            std::thread::spawn(move || {
                let host = format!("127.0.0.1:{port}");
                let (status, _, body) = req(
                    port,
                    "POST",
                    &format!("/api/artifacts/{artifact}/markview"),
                    &host,
                    Some(&cookie),
                    Some(r#"{"review":false}"#),
                );
                (status, json(&body))
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|t| t.join().unwrap())
        .collect();
    assert!(results.iter().all(|r| r.0 == 200), "{results:?}");
    assert_eq!(results[0].1["session"]["id"], results[1].1["session"]["id"]);
    let sessions = markview_data(&h, &cookie)["sessions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(sessions.len(), 1);
    stop_markview(&h, &cookie, sessions[0]["id"].as_str().unwrap());
}

#[test]
fn synthetic_markview_refuses_broad_roots_bad_bodies_and_hides_internals() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let base = std::fs::canonicalize(work.path()).unwrap();
    let home = base.join("home");
    std::fs::create_dir_all(home.join("notes")).unwrap();
    std::fs::write(home.join("README.md"), "# home\n").unwrap();
    std::fs::write(home.join("notes/a.md"), "# a\n").unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("HOME", home.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (_, readme) = attach_local(&h, &cookie, &home.join("README.md"));
    let (status, refused) = open_markview(&h, &cookie, &readme, false);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("Choose a narrower folder"),
        "{refused}"
    );
    let (_, notes) = attach_local(&h, &cookie, &home.join("notes/a.md"));
    for body in ["{", r#"{"review":true,"extra":1}"#, r#"{"review":"yes"}"#] {
        let (status, _, reply) = req(
            h.port,
            "POST",
            &format!("/api/artifacts/{notes}/markview"),
            &format!("127.0.0.1:{}", h.port),
            Some(&cookie),
            Some(body),
        );
        assert_eq!(status, 400, "{body}: {reply}");
    }
    assert_eq!(
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .map_or(0, Vec::len),
        0
    );
    let (status, opened) = open_markview(&h, &cookie, &notes, false);
    assert_eq!(status, 200, "{opened}");
    let shown = serde_json::to_string(&markview_data(&h, &cookie)).unwrap() + &opened.to_string();
    assert!(
        !shown.contains(dir.path().to_str().unwrap()),
        "no state-directory path: {shown}"
    );
    assert_eq!(opened["session"]["pid"], 0, "the PID stays server-side");
    stop_markview(&h, &cookie, opened["session"]["id"].as_str().unwrap());
}

#[test]
fn synthetic_markview_a_serve_open_leaves_a_waiting_review_alone_and_the_reverse() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (status, review) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(status, 200, "{review}");
    let review_port = review["session"]["port"].as_u64().unwrap();
    let (status, serve) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{serve}");
    assert!(
        markview_port_open(review_port),
        "a serve open must not stop a waiting review"
    );
    let serve_port = serve["session"]["port"].as_u64().unwrap();
    assert_ne!(review_port, serve_port);
    // The reverse: a second review open reuses the waiting review and leaves the serve alone.
    let (_, again) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(again["session"]["id"], review["session"]["id"]);
    assert!(
        markview_port_open(serve_port),
        "a review open must not stop a live serve session"
    );
    tools.set("verdict", "approved");
    wait_for_state("the verdict", Duration::from_secs(15), || {
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == review["session"]["id"] && s["verdict"]["outcome"] == "approved")
    });
    stop_markview(&h, &cookie, serve["session"]["id"].as_str().unwrap());
}

#[test]
fn synthetic_markview_a_failed_stop_keeps_the_record_and_retries() {
    use std::os::unix::fs::PermissionsExt;
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    // A `ps` stub that fails while a control file exists and otherwise runs the real one.
    let ps = tools.dir.path().join("ps");
    std::fs::write(
        &ps,
        format!(
            "#!/bin/sh\n[ -e '{0}/psfail' ] && exit 3\nexec /bin/ps \"$@\"\n",
            tools.dir.path().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ps, std::fs::Permissions::from_mode(0o755)).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("DROVER_PS_BIN", ps.to_str().unwrap()),
            ("DROVER_MARKVIEW_IDLE_SECS", "1"),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (status, opened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{opened}");
    let port = opened["session"]["port"].as_u64().unwrap();
    tools.set("psfail", "");
    std::thread::sleep(Duration::from_secs(12));
    assert!(
        markview_port_open(port),
        "the idle sweep cannot verify, so it must not forget the process"
    );
    assert_eq!(
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .map_or(0, Vec::len),
        1
    );
    std::fs::remove_file(tools.dir.path().join("psfail")).unwrap();
    wait_for_state("the retry to stop it", Duration::from_secs(20), || {
        !markview_port_open(port)
            && markview_data(&h, &cookie)["sessions"]
                .as_array()
                .is_none_or(|s| s.is_empty())
    });
}

#[test]
fn synthetic_markview_refuses_a_root_holding_an_aliased_token_file() {
    use std::os::unix::fs::PermissionsExt;
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let base = std::fs::canonicalize(work.path()).unwrap();
    let docs = base.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    std::fs::write(docs.join("tokens.json"), "{}").unwrap();
    std::fs::set_permissions(
        docs.join("tokens.json"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    std::os::unix::fs::symlink(&docs, base.join("alias")).unwrap();
    let alias_tokens = base.join("alias/tokens.json");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("DROVER_GITHUB_TOKENS_FILE", alias_tokens.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (status, refused) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("Choose a narrower folder"),
        "{refused}"
    );
}

fn stop(mut h: Hub) {
    h.child.kill().unwrap();
    h.child.wait().unwrap();
}

#[test]
fn a_changed_authentication_context_still_refuses_the_confirmation() {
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
    let host = format!("127.0.0.1:{}", h.port);
    let body = serde_json::json!({ "cwd": cwd }).to_string();
    let (status, _, preview) = req_raw(
        h.port,
        "POST",
        &format!("/api/workstreams/{ws}/runs"),
        &host,
        Some(&cookie),
        Some(&body),
    );
    assert_eq!(status, 400, "{preview}");
    let id = json(&preview)["confirmation_id"]
        .as_str()
        .expect("a preview carries its confirmation")
        .to_string();
    // The checkout gains project settings after the preview: the execution
    // context the owner saw is no longer the one a launch would run in.
    std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
    std::fs::write(dir.path().join(".claude/settings.json"), "{}").unwrap();
    let confirm = serde_json::json!({ "confirmation_id": id }).to_string();
    let (_, _, refused) = req_raw(
        h.port,
        "POST",
        "/api/authentication/confirm",
        &host,
        Some(&cookie),
        Some(&confirm),
    );
    let refused = json(&refused);
    assert_eq!(refused["result"]["ok"], false, "{refused}");
    let message = refused["result"]["error"].as_str().unwrap_or_default();
    assert!(
        message.contains("Authentication or execution context changed")
            && message.contains("Nothing launched"),
        "{refused}"
    );
    assert_eq!(count(&log, "tab create"), 0);
    assert_eq!(count(&log, "workspace create --cwd"), 0);
}

// ---- Remote Markview sessions through a same-port forward (R07, ticket 24) ----
// SYNTHETIC: the "remote" spoke is a real `drover spoke` process on this machine reached
// through the fake ssh relay, with the stand-in `markview` above. Both "ends" share one
// loopback, so the forward is a stand-in too: a wrapper `ssh` that records every `-L`
// invocation and sleeps instead of tunnelling. No real ssh forward is ever started, and no
// real host is used. The real remote proof is owner-run; see docs/artifacts.md.
const FAKE_FORWARD_SSH: &str = r##"#!/usr/bin/env python3
import os, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[1:]
if '-L' in args:
    open(os.path.join(HERE, 'forward.log'), 'a').write(' '.join(args) + '\n')
    if os.path.exists(os.path.join(HERE, 'forward-fails')):
        sys.stderr.write('bind [127.0.0.1]: Address already in use\n')
        sys.exit(255)
    end = time.time() + 600
    while time.time() < end:
        time.sleep(0.2)
    sys.exit(0)
os.execv(sys.argv[0] + '.relay', [sys.argv[0] + '.relay'] + args)
"##;

struct MarkviewRemote {
    _tools: MarkviewFixture,
    wrapper: std::path::PathBuf,
    // Declared before the hub and spoke so any leftover Markview or forward is stopped first.
    _reaper: RemoteSessionReaper,
    hub: Hub,
    cookie: String,
    dir: tempfile::TempDir,
    hub_dir: std::path::PathBuf,
    hub_args: Vec<String>,
    spoke: Spoke,
}

impl MarkviewRemote {
    fn new(spoke_env: &[(&str, &str)], hub_env: &[(&str, &str)]) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let tools = MarkviewFixture::new();
        let dir = tempfile::tempdir().unwrap();
        let p = std::fs::canonicalize(dir.path()).unwrap();
        let bin = p.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let wrapper = bin.join("ssh");
        std::fs::write(&wrapper, FAKE_FORWARD_SSH).unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(FAKE_SSH, bin.join("ssh.relay")).unwrap();
        let tools_bin = tools.bin();
        let mut env = vec![("DROVER_MARKVIEW_BIN", tools_bin.as_str())];
        env.extend_from_slice(spoke_env);
        let spoke = start_spoke(&p.join("spoke"), &env);
        let (down, pids) = (p.join("ssh-down"), p.join("ssh-pids"));
        let mut hub_env = hub_env.to_vec();
        hub_env.push(("FAKE_HERDR_LOG", "/dev/null"));
        hub_env.push(("FAKE_SSH_DOWN", down.to_str().unwrap()));
        hub_env.push(("FAKE_SSH_PIDFILE", pids.to_str().unwrap()));
        let extra: Vec<String> = [
            "--host",
            "linux=fakehost",
            "--ssh-bin",
            wrapper.to_str().unwrap(),
            "--remote-drover",
            env!("CARGO_BIN_EXE_drover"),
            "--spoke-socket",
            spoke.socket.to_str().unwrap(),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        std::fs::create_dir_all(p.join("hub")).unwrap();
        let hub = start_args(&p.join("hub"), "demo", FAKE_HERDR, &hub_env, &extra);
        let hub_args = extra.clone();
        let cookie = login(&hub);
        wait_host(&hub, &cookie, "the host to connect", |h| {
            h["state"] == "connected" && h["spoke_id"].is_string()
        });
        Self {
            _reaper: RemoteSessionReaper(p.join("hub")),
            _tools: tools,
            wrapper,
            hub,
            cookie,
            hub_dir: p.join("hub"),
            hub_args,
            dir,
            spoke,
        }
    }
    /// Stop the hub and start another on the same state with different environment.
    fn restart_hub(&mut self, hub_env: &[(&str, &str)]) {
        self.hub.child.kill().ok();
        self.hub.child.wait().ok();
        let mut env = hub_env.to_vec();
        env.push(("FAKE_HERDR_LOG", "/dev/null"));
        self.hub = start_args(&self.hub_dir, "demo", FAKE_HERDR, &env, &self.hub_args);
        self.cookie = login(&self.hub);
        wait_host(&self.hub, &self.cookie, "the host to connect", |h| {
            h["state"] == "connected" && h["spoke_id"].is_string()
        });
    }
    fn docs(&self, name: &str) -> std::path::PathBuf {
        let docs = std::fs::canonicalize(self.dir.path())
            .unwrap()
            .join("remote-work")
            .join(name);
        std::fs::create_dir_all(&docs).unwrap();
        docs
    }
    fn forwards(&self) -> Vec<String> {
        std::fs::read_to_string(self.wrapper.with_file_name("forward.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
    /// Attach a file on the remote host `linux`; returns its artifact id.
    fn attach(&self, path: &std::path::Path) -> String {
        let (_, project) = post(
            &self.hub,
            &self.cookie,
            "/api/projects",
            r#"{"name":"Remote Markview"}"#,
        );
        let project_id = project["project"]["id"].as_str().unwrap().to_string();
        let body = serde_json::json!({"scope":{"kind":"project","id":project_id},"reference":{"kind":"file","host":"linux","path":path},"group":"doc"}).to_string();
        let (status, attached) = post(&self.hub, &self.cookie, "/api/artifacts/attach", &body);
        assert_eq!(status, 200, "{attached}");
        attached["artifact"]["id"].as_str().unwrap().to_string()
    }
    fn open(&self, artifact: &str, review: bool) -> (u16, serde_json::Value) {
        open_markview(&self.hub, &self.cookie, artifact, review)
    }
    fn sessions(&self) -> serde_json::Value {
        markview_data(&self.hub, &self.cookie)["sessions"].clone()
    }
}

/// Stops every remote Markview and forward a test started, verifying identity first. The
/// "remote" is this machine, so the recorded PID is checked as if local; the hub itself never does.
struct RemoteSessionReaper(std::path::PathBuf);

impl Drop for RemoteSessionReaper {
    fn drop(&mut self) {
        let Ok(text) = std::fs::read_to_string(state_file(&self.0)) else {
            return;
        };
        for session in json(&text)["artifact_data"]["markview"]["sessions"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Ok(mut session) =
                serde_json::from_value::<drover::artifacts::MarkviewSession>(session.clone())
            else {
                continue;
            };
            if let Some(forward) = &session.forward {
                let _ = drover::artifacts::stop_forward(forward);
            }
            if session.running() {
                session.host = "local".into();
                let _ = drover::artifacts::stop_markview_process(&session);
            }
        }
    }
}

fn process_listing(pid: u64) -> String {
    markview_args(pid)
}

fn recorded_session(hub_dir: &std::path::Path, id: &str) -> drover::artifacts::MarkviewSession {
    let state = json(&std::fs::read_to_string(state_file(hub_dir)).unwrap());
    let session = state["artifact_data"]["markview"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no recorded session {id}"))
        .clone();
    serde_json::from_value(session).unwrap()
}

#[test]
fn synthetic_remote_markview_without_a_declared_browser_shows_the_exact_ssh_command() {
    let r = MarkviewRemote::new(&[], &[]);
    let docs = r.docs("plain");
    std::fs::write(docs.join("design.md"), "# Design\n").unwrap();
    let artifact = r.attach(&docs.join("design.md"));
    let (status, opened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{opened}");
    let session = &opened["session"];
    let port = session["port"].as_u64().unwrap();
    assert_eq!(session["host"], "linux");
    assert_eq!(session["root"], docs.to_string_lossy().as_ref());
    assert_eq!(session["forward"]["state"], "command");
    assert_eq!(
        session["forward"]["command"],
        format!("ssh -N -L 127.0.0.1:{port}:127.0.0.1:{port} -- fakehost")
    );
    assert!(session["forward"]["detail"]
        .as_str()
        .unwrap()
        .contains("read-only page"));
    assert_eq!(opened["url"], format!("http://127.0.0.1:{port}/"));
    assert!(
        r.forwards().is_empty(),
        "the hub must not start a forward unless the owner declared the browser is on the hub: {:?}",
        r.forwards()
    );
    // The spoke, not the hub, owns the process: the owner view hides PIDs and ssh internals.
    assert_eq!(session["pid"], 0);
    assert!(session["forward"]["pid"] == 0 && session["forward"]["args"] == serde_json::json!([]));
    assert!(markview_port_open(port));
    assert!(docs.join(".markview").is_dir());
    let key = format!("linux:{}", docs.display());
    assert!(markview_data(&r.hub, &r.cookie)["created_dirs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d == key.as_str()));
    let id = session["id"].as_str().unwrap().to_string();
    let recorded = recorded_session(&r.hub_dir, &id);
    let args = process_listing(recorded.pid as u64);
    assert!(
        args.contains("--serve")
            && args.contains("--annotate")
            && args.contains(&format!("--port {port}")),
        "{args}"
    );
    // Reopening reuses the verified remote session.
    let (_, again) = r.open(&artifact, false);
    assert_eq!(again["reused"], true, "{again}");
    assert_eq!(again["session"]["id"], id.as_str());
    let (status, stopped) = stop_markview(&r.hub, &r.cookie, &id);
    assert_eq!(status, 200, "{stopped}");
    assert!(!markview_port_open(port));
    assert_eq!(process_listing(recorded.pid as u64), "");
    assert!(docs.join(".markview").is_dir(), "never deleted");
    assert!(r.sessions().as_array().unwrap().is_empty());
}

/// The remote-shares-loopback seam tells the stand-in remote Markview and the hub's forward
/// apart by listing listener PIDs, which needs `lsof`; tests that rely on it skip without it.
fn lsof_available() -> bool {
    Command::new("lsof").arg("-v").output().is_ok()
}

#[test]
fn synthetic_remote_markview_starts_a_hub_forward_only_when_the_browser_is_declared_on_the_hub() {
    if !lsof_available() {
        eprintln!("SKIPPED: lsof is not available");
        return;
    }
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    let docs = r.docs("hub");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (status, opened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{opened}");
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let port = opened["session"]["port"].as_u64().unwrap();
    assert_eq!(opened["session"]["forward"]["state"], "running");
    let forward = recorded_session(&r.hub_dir, &id).forward.unwrap();
    assert!(forward.pid > 0 && forward.process.is_some());
    let expected = format!("-L 127.0.0.1:{port}:127.0.0.1:{port} -- fakehost");
    let listing = process_listing(forward.pid as u64);
    assert!(
        listing.contains("-N")
            && listing.contains(&expected)
            && listing.contains("ExitOnForwardFailure=yes"),
        "{listing}"
    );
    assert_eq!(r.forwards().len(), 1, "{:?}", r.forwards());
    // Reuse keeps the same verified forward instead of starting another.
    let (_, again) = r.open(&artifact, false);
    assert_eq!(again["reused"], true);
    assert_eq!(r.forwards().len(), 1);
    assert_eq!(
        recorded_session(&r.hub_dir, &id).forward.unwrap().pid,
        forward.pid
    );
    // A stop ends the remote session and only Drover's own forward.
    let (status, stopped) = stop_markview(&r.hub, &r.cookie, &id);
    assert_eq!(status, 200, "{stopped}");
    wait_for_state("the forward to exit", Duration::from_secs(5), || {
        process_listing(forward.pid as u64).is_empty()
    });
    assert!(!markview_port_open(port));
}

#[test]
fn synthetic_remote_markview_forward_loss_is_rebuilt_and_a_foreign_process_is_never_signaled() {
    if !lsof_available() {
        eprintln!("SKIPPED: lsof is not available");
        return;
    }
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    let docs = r.docs("loss");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let first = recorded_session(&r.hub_dir, &id).forward.unwrap();
    // Kill the forward as a network drop would; the next open rebuilds it.
    stop_forward_for_test(&first);
    wait_for_state("the forward to exit", Duration::from_secs(5), || {
        process_listing(first.pid as u64).is_empty()
    });
    let (status, again) = r.open(&artifact, false);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["reused"], true);
    let second = recorded_session(&r.hub_dir, &id).forward.unwrap();
    assert_ne!(second.pid, first.pid);
    assert_eq!(r.forwards().len(), 2);
    // Corrupt the recorded identity so it names a process Drover did not start: a stop must
    // refuse to signal it and say so.
    let mut foreign = Command::new("sleep").arg("30").spawn().unwrap();
    let stopped_first = {
        let mut f = second.clone();
        f.pid = foreign.id();
        drover::artifacts::stop_forward(&f)
    };
    assert!(
        stopped_first.is_err(),
        "a process that is not the recorded forward must not be signaled"
    );
    assert!(
        foreign.try_wait().unwrap().is_none(),
        "foreign process was signaled"
    );
    let _ = foreign.kill();
    let _ = foreign.wait();
    stop_markview(&r.hub, &r.cookie, &id);
}

fn stop_forward_for_test(forward: &drover::artifacts::MarkviewForward) {
    drover::artifacts::stop_forward(forward).expect("stop the test's own forward");
}

#[test]
fn synthetic_remote_markview_port_mismatch_is_a_read_only_page_failure_state() {
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    std::fs::write(r.wrapper.with_file_name("forward-fails"), "").unwrap();
    let docs = r.docs("mismatch");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (status, opened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{opened}");
    let forward = &opened["session"]["forward"];
    assert_eq!(forward["state"], "port_mismatch", "{opened}");
    assert!(forward["detail"]
        .as_str()
        .unwrap()
        .starts_with("Read-only page"));
    let port = opened["session"]["port"].as_u64().unwrap();
    assert_eq!(
        forward["command"],
        format!("ssh -N -L 127.0.0.1:{port}:127.0.0.1:{port} -- fakehost")
    );
    assert_eq!(forward["pid"], 0);
    // The session stays recorded so the owner can stop it; no forward process is left.
    let id = opened["session"]["id"].as_str().unwrap();
    assert!(r
        .sessions()
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == id));
    assert_eq!(stop_markview(&r.hub, &r.cookie, id).0, 200);
}

#[test]
fn synthetic_remote_markview_idle_stop_ends_the_session_and_its_forward() {
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_MARKVIEW_IDLE_SECS", "1"),
        ],
    );
    let docs = r.docs("idle");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let port = opened["session"]["port"].as_u64().unwrap();
    let recorded = recorded_session(&r.hub_dir, &id);
    let (pid, forward_pid) = (recorded.pid as u64, recorded.forward.unwrap().pid as u64);
    wait_for_state("the idle sweep", Duration::from_secs(25), || {
        r.sessions().as_array().unwrap().is_empty()
    });
    assert!(!markview_port_open(port));
    assert_eq!(process_listing(pid), "");
    wait_for_state("the forward to exit", Duration::from_secs(5), || {
        process_listing(forward_pid).is_empty()
    });
    let (status, reopened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{reopened}");
    assert_eq!(reopened["reused"], false);
    stop_markview(
        &r.hub,
        &r.cookie,
        reopened["session"]["id"].as_str().unwrap(),
    );
}

#[test]
fn synthetic_remote_markview_review_verdict_comes_from_the_spoke() {
    let r = MarkviewRemote::new(&[], &[]);
    let docs = r.docs("review");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    r._tools.set("verdict", "");
    let (status, opened) = r.open(&artifact, true);
    assert_eq!(status, 200, "{opened}");
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    assert_eq!(opened["session"]["kind"], "review");
    let args = process_listing(recorded_session(&r.hub_dir, &id).pid as u64);
    assert!(
        args.contains("--review") && args.contains("--gate"),
        "{args}"
    );
    r._tools.set("verdict", "changes");
    wait_for_state("the review verdict", Duration::from_secs(20), || {
        r.sessions()
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id.as_str() && s["verdict"].is_object())
    });
    let finished = r
        .sessions()
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(finished["verdict"]["outcome"], "changes_requested");
    assert_eq!(finished["verdict"]["source"], "review_stdout");
    assert!(finished["ended_ms"].is_u64());
}

#[test]
fn synthetic_remote_markview_refuses_roots_by_the_remote_hosts_own_home() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    std::fs::create_dir_all(home_path.join(".ssh")).unwrap();
    std::fs::create_dir_all(home_path.join("project")).unwrap();
    std::fs::write(home_path.join("loose.md"), "# loose\n").unwrap();
    std::fs::write(home_path.join(".ssh/notes.md"), "# keys\n").unwrap();
    std::fs::write(home_path.join("project/ok.md"), "# ok\n").unwrap();
    let r = MarkviewRemote::new(&[("HOME", home_path.to_str().unwrap())], &[]);
    for (path, why) in [
        (home_path.join("loose.md"), "home directory"),
        (home_path.join(".ssh/notes.md"), "credentials"),
    ] {
        let artifact = r.attach(&path);
        let (status, refused) = r.open(&artifact, false);
        assert_eq!(status, 400, "{path:?}: {refused}");
        let error = refused["error"].as_str().unwrap();
        assert!(
            error.contains("Choose a narrower folder") && error.contains(why),
            "{path:?}: {error}"
        );
    }
    assert!(!home_path.join(".markview").exists());
    // The hub's HOME is irrelevant: a root fine by the remote's own HOME opens.
    let artifact = r.attach(&home_path.join("project/ok.md"));
    let (status, opened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{opened}");
    stop_markview(&r.hub, &r.cookie, opened["session"]["id"].as_str().unwrap());
    assert!(r.sessions().as_array().unwrap().is_empty());
}

#[test]
fn synthetic_remote_markview_reports_actionable_failures() {
    let r = MarkviewRemote::new(&[], &[]);
    let docs = r.docs("fail");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    // Missing source on the remote host.
    let gone = r.attach(&docs.join("nope.md"));
    let (status, missing) = r.open(&gone, false);
    assert_eq!(status, 400, "{missing}");
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("Source missing"),
        "{missing}"
    );
    // Markview too old on the remote host.
    r._tools.set("mode", "old");
    let (status, old) = r.open(&artifact, false);
    assert_eq!(status, 400, "{old}");
    assert!(
        old["error"]
            .as_str()
            .unwrap()
            .contains("missing or too old"),
        "{old}"
    );
    r._tools.set("mode", "");
    // A port already used on the source host is refused by the spoke with its own kind.
    let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    let reply = spoke_rpc(
        &r.spoke,
        serde_json::json!({"op":"markview_open","path":docs.join("a.md"),"review":false,"port":port,"session_id":"mv_abc123"}),
    );
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["error"]["kind"], "port_in_use", "{reply}");
    drop(taken);
    // An unknown or forged session is never checked or signaled by the spoke.
    let reply = spoke_rpc(
        &r.spoke,
        serde_json::json!({"op":"markview_stop","session":{"id":"nope","artifact_id":"","kind":"serve","root":"/","target":"/","collection":false,"annotate":true,"read_only":false,"port":1,"pid":1,"started_ms":0,"last_used_ms":0}}),
    );
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["error"]["kind"], "bad_request", "{reply}");
}

#[test]
fn synthetic_remote_markview_reopen_without_the_declaration_stops_the_old_forward_it_owns() {
    if !lsof_available() {
        eprintln!("SKIPPED: lsof is not available");
        return;
    }
    let mut r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    let docs = r.docs("orphan");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let first = recorded_session(&r.hub_dir, &id).forward.unwrap();
    assert!(first.pid > 0);
    // The owner drops the declaration and restarts the hub; the session is reused.
    r.restart_hub(&[]);
    let (status, again) = r.open(&artifact, false);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["reused"], true);
    // The running ssh -L must not be orphaned: it is stopped through its recorded
    // identity before the record is replaced by the command note.
    wait_for_state("the old forward to exit", Duration::from_secs(5), || {
        process_listing(first.pid as u64).is_empty()
    });
    assert_eq!(again["session"]["forward"]["state"], "command");
    assert_eq!(recorded_session(&r.hub_dir, &id).forward.unwrap().pid, 0);
    stop_markview(&r.hub, &r.cookie, &id);
}

#[test]
fn synthetic_remote_markview_a_forward_lost_after_open_is_shown_without_a_reopen() {
    if !lsof_available() {
        eprintln!("SKIPPED: lsof is not available");
        return;
    }
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    let docs = r.docs("lost");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let forward = recorded_session(&r.hub_dir, &id).forward.unwrap();
    stop_forward_for_test(&forward);
    wait_for_state("the forward to exit", Duration::from_secs(5), || {
        process_listing(forward.pid as u64).is_empty()
    });
    wait_for_state("the loss to be shown", Duration::from_secs(20), || {
        r.sessions()
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id.as_str() && s["forward"]["state"] == "failed")
    });
    let shown = r
        .sessions()
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap()
        .clone();
    assert!(shown["forward"]["detail"]
        .as_str()
        .unwrap()
        .contains("Forward lost"));
    assert!(shown["forward"]["command"]
        .as_str()
        .unwrap()
        .starts_with("ssh -N -L"));
    // The session stays recorded and is not restarted silently.
    assert!(shown["ended_ms"].is_null());
    assert_eq!(r.forwards().len(), 1);
    stop_markview(&r.hub, &r.cookie, &id);
}

#[test]
fn synthetic_remote_markview_stop_with_the_spoke_offline_keeps_the_record_and_retries() {
    let r = MarkviewRemote::new(&[], &[]);
    let docs = r.docs("offline");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let port = opened["session"]["port"].as_u64().unwrap();
    let (down, pids) = (r.dir.path().join("ssh-down"), r.dir.path().join("ssh-pids"));
    std::fs::write(&down, "").unwrap();
    cut_relays(&pids);
    let (status, refused) = stop_markview(&r.hub, &r.cookie, &id);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("not reachable"),
        "{refused}"
    );
    // Nothing was signaled or forgotten: the record and the process remain.
    assert!(r
        .sessions()
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == id.as_str() && s["ended_ms"].is_null()));
    assert!(markview_port_open(port));
    std::fs::remove_file(&down).unwrap();
    wait_host(&r.hub, &r.cookie, "the host to reconnect", |h| {
        h["state"] == "connected"
    });
    let (status, stopped) = stop_markview(&r.hub, &r.cookie, &id);
    assert_eq!(status, 200, "{stopped}");
    assert!(!markview_port_open(port));
}
