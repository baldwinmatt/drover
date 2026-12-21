use crate::common::*;
use std::io::{Read, Write};
use std::process::Command;
use std::time::{Duration, Instant};

// A bounded mock HTTP peer verifies the fixture's consent transport itself;
// it does not start a hub, native CLI, model, service or SSH process.
fn authentication_fixture_peer(
    replies: Vec<(u16, serde_json::Value)>,
) -> (u16, std::thread::JoinHandle<Vec<String>>) {
    use std::io::BufRead;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let worker = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, reply) in replies {
            let deadline = Instant::now() + Duration::from_secs(3);
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // An accepted socket inherits the listener's non-blocking
                        // mode on macOS, which turns the read timeout below into an
                        // immediate WouldBlock whenever the request has not yet
                        // arrived (a loaded machine).
                        stream.set_nonblocking(false).unwrap();
                        break stream;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "fixture consent did not send its expected single request"
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("fixture accept failed: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = std::io::BufReader::new(stream);
            let mut request = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap();
                }
                request.push_str(&line);
                if line == "\r\n" {
                    break;
                }
                assert!(request.len() < 16384);
            }
            assert!(length <= 65536, "fixture request exceeded its bounded body");
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            request.push_str(std::str::from_utf8(&body).unwrap());
            requests.push(request);
            let body = reply.to_string();
            write!(reader.get_mut(),"HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
        requests
    });
    (port, worker)
}

#[test]
fn synthetic_consent_confirms_exact_challenge_without_resending_launch_payload() {
    let original = r#"{"request_id":"immutable-request","expected":{"private_prompt":"preserve exactly","revision":7}}"#;
    let (port, peer) = authentication_fixture_peer(vec![
        (
            400,
            serde_json::json!({"ok":false,"authentication":{"status":"unable_to_determine"},"confirmation_id":"opaque-exact-challenge"}),
        ),
        (
            200,
            serde_json::json!({"ok":true,"result":{"ok":true,"run":{"id":"accepted-once"}}}),
        ),
    ]);
    let reply = req(
        port,
        "POST",
        "/api/source-launches",
        &format!("127.0.0.1:{port}"),
        Some("fixture-cookie"),
        Some(original),
    );
    assert_eq!(reply.0, 200);
    assert_eq!(json(&reply.2)["run"]["id"], "accepted-once");
    let sent = peer.join().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].starts_with("POST /api/source-launches HTTP/1.1\r\n"));
    assert_eq!(sent[0].split_once("\r\n\r\n").unwrap().1, original);
    assert!(sent[1].starts_with("POST /api/authentication/confirm HTTP/1.1\r\n"));
    assert!(sent[1].contains("Cookie: fixture-cookie\r\n"));
    assert_eq!(
        json(sent[1].split_once("\r\n\r\n").unwrap().1),
        serde_json::json!({"confirmation_id":"opaque-exact-challenge"})
    );
}

#[test]
fn synthetic_consent_cannot_hide_blocking_status_or_confirm_unrelated_mutations() {
    for (path, status) in [
        ("/api/source-launches", "missing"),
        ("/api/continuation-requests", "signed_out"),
        ("/api/workstreams/w/runs", "unsupported"),
        ("/api/projects", "unable_to_determine"),
    ] {
        // Even an erroneous server-supplied ID cannot let this fixture helper
        // turn a blocking result or unrelated mutation into a consent.
        let blocked = serde_json::json!({"ok":false,"authentication":{"status":status},"confirmation_id":"must-not-be-used"});
        let (port, peer) = authentication_fixture_peer(vec![(400, blocked.clone())]);
        let reply = req(
            port,
            "POST",
            path,
            &format!("127.0.0.1:{port}"),
            Some("fixture-cookie"),
            Some("{}"),
        );
        assert_eq!(reply.0, 400);
        assert_eq!(json(&reply.2), blocked);
        assert_eq!(peer.join().unwrap().len(), 1);
    }
}

#[test]
fn synthetic_status_tools_refuse_login_model_and_unknown_arguments() {
    let owned = synthetic_authentication();
    for cli in ["claude", "codex", "opencode"] {
        for args in [
            &["auth", "login"][..],
            &["login"][..],
            &["--prompt", "must-not-run"][..],
            &["auth", "status", "unexpected"][..],
        ] {
            let output = Command::new(owned.path().join(cli))
                .args(args)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(93),
                "synthetic {cli} accepted {args:?}"
            );
            assert!(output.stdout.is_empty() && output.stderr.is_empty());
        }
    }
}

#[test]
fn a_signed_in_cli_launches_at_once_without_a_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let host = format!("127.0.0.1:{}", h.port);
    let body = serde_json::json!({ "cwd": dir.path().to_str().unwrap() }).to_string();
    let (status, _, launched) = req_raw(
        h.port,
        "POST",
        &format!("/api/workstreams/{ws}/runs"),
        &host,
        Some(&cookie),
        Some(&body),
    );
    assert_eq!(status, 200, "{launched}");
    assert!(json(&launched)["confirmation_id"].is_null(), "{launched}");
    wait_until("the launch creates its tab", || {
        count(&log, "tab create") == 1
    });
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
    make_claude_status_inconclusive(&h);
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
