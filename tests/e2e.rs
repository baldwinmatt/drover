//! End to end: real `drover hub` process, raw HTTP, fake Herdr fixture.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Hub {
    child: Child,
    port: u16,
    token: String,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn start(dir: &std::path::Path, session: &str) -> Hub {
    start_with(dir, session, &[])
}

const FAKE_HERDR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-herdr.sh");

fn start_with(dir: &std::path::Path, session: &str, env: &[(&str, &str)]) -> Hub {
    start_bin(dir, session, FAKE_HERDR, env)
}

/// Spawn a hub on a free port. `free_port` releases the port before the hub
/// binds it, so another test's hub can take it first: when our child exits
/// early, pick a new port and try again.
fn start_bin(dir: &std::path::Path, session: &str, bin: &str, env: &[(&str, &str)]) -> Hub {
    for _ in 0..5 {
        let port = free_port();
        let mut child = Command::new(env!("CARGO_BIN_EXE_drover"))
            .envs(env.iter().copied())
            .args(["hub", "--state-dir"])
            .arg(dir)
            .args(["--herdr-session", session, "--herdr-bin", bin, "--listen"])
            .arg(format!("127.0.0.1:{port}"))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let up = loop {
            // Only our own child counts: a connect could reach someone else's hub.
            if child.try_wait().unwrap().is_some() {
                break false;
            }
            if TcpStream::connect(("127.0.0.1", port)).is_ok() && dir.join("auth-token").exists() {
                std::thread::sleep(Duration::from_millis(50));
                break child.try_wait().unwrap().is_none();
            }
            assert!(Instant::now() < deadline, "hub did not start");
            std::thread::sleep(Duration::from_millis(50));
        };
        if up {
            let token = std::fs::read_to_string(dir.join("auth-token"))
                .unwrap()
                .trim()
                .to_string();
            return Hub { child, port, token };
        }
    }
    panic!("hub could not bind a port after 5 attempts");
}

/// Returns (status, headers-lowercased, body).
fn req(
    port: u16,
    method: &str,
    path: &str,
    host: &str,
    cookie: Option<&str>,
    body: Option<&str>,
) -> (u16, String, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let body = body.unwrap_or("");
    let mut r = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    if let Some(c) = cookie {
        r += &format!("Cookie: {c}\r\n");
    }
    if !body.is_empty() {
        r += &format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
    }
    s.write_all(format!("{r}\r\n{body}").as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, head.to_lowercase(), body.to_string())
}

fn login(h: &Hub) -> String {
    let host = format!("127.0.0.1:{}", h.port);
    let (st, head, _) = req(
        h.port,
        "POST",
        "/api/login",
        &host,
        None,
        Some(&format!(r#"{{"token":"{}"}}"#, h.token)),
    );
    assert_eq!(st, 200);
    let c = head.lines().find(|l| l.starts_with("set-cookie:")).unwrap();
    assert!(c.contains("httponly") && c.contains("samesite=strict"));
    c["set-cookie:".len()..]
        .trim()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).unwrap()
}

#[test]
fn full_flow_with_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = start(dir.path(), "demo");
    let host = format!("127.0.0.1:{}", h.port);

    // Unauthenticated API and bad token are rejected; UI shell is served.
    assert_eq!(
        req(h.port, "GET", "/api/overview", &host, None, None).0,
        401
    );
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/login",
            &host,
            None,
            Some(r#"{"token":"wrong"}"#)
        )
        .0,
        401
    );
    assert_eq!(req(h.port, "GET", "/", &host, None, None).0, 200);
    // Non-loopback Host header is refused.
    assert_eq!(req(h.port, "GET", "/", "evil.example", None, None).0, 403);

    let cookie = login(&h);
    let c = Some(cookie.as_str());
    let (st, _, b) = req(
        h.port,
        "POST",
        "/api/projects",
        &host,
        c,
        Some(r#"{"name":"Alpha"}"#),
    );
    assert_eq!(st, 200, "{b}");
    let pid = json(&b)["project"]["id"].as_str().unwrap().to_string();
    let (st, _, _) = req(
        h.port,
        "POST",
        &format!("/api/projects/{pid}/workstreams"),
        &host,
        c,
        Some(r#"{"name":"feature-x"}"#),
    );
    assert_eq!(st, 200);
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/projects/nope/workstreams",
            &host,
            c,
            Some(r#"{"name":"x"}"#)
        )
        .0,
        400
    );
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/projects",
            &host,
            c,
            Some(r#"{"name":"  "}"#)
        )
        .0,
        400
    );

    // Live panes from the fixture.
    let (st, _, b) = req(h.port, "GET", "/api/panes", &host, c, None);
    assert_eq!(st, 200);
    let v = json(&b);
    assert_eq!(v["panes"].as_array().unwrap().len(), 2);
    assert_eq!(v["panes"][0]["agent"], "claude");
    assert!(v["error"].is_null());

    // Restart: same state dir, state survives and the token is reused.
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h2 = start(dir.path(), "demo");
    assert_eq!(h2.token, h.token);
    let host2 = format!("127.0.0.1:{}", h2.port);
    // Old session cookie does not survive (sessions are in memory).
    assert_eq!(req(h2.port, "GET", "/api/overview", &host2, c, None).0, 401);
    let cookie2 = login(&h2);
    let (_, _, b) = req(
        h2.port,
        "GET",
        "/api/overview",
        &host2,
        Some(&cookie2),
        None,
    );
    let v = json(&b);
    assert_eq!(v["projects"][0]["name"], "Alpha");
    assert_eq!(v["workstreams"][0]["name"], "feature-x");
    assert_eq!(v["workstreams"][0]["project_id"], pid);
}

#[test]
fn unavailable_session_shows_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "ghost");
    let host = format!("127.0.0.1:{}", h.port);
    let cookie = login(&h);
    let (st, _, b) = req(h.port, "GET", "/api/panes", &host, Some(&cookie), None);
    assert_eq!(st, 200);
    let v = json(&b);
    assert!(v["panes"].is_null());
    assert_eq!(v["error"]["kind"], "unavailable");
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(
        msg.contains("ghost") && msg.contains("no running herdr server"),
        "{msg}"
    );
}

#[test]
fn missing_herdr_binary_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let h = start_bin(dir.path(), "demo", "/nonexistent/herdr", &[]);
    let host = format!("127.0.0.1:{}", h.port);
    let cookie = login(&h);
    let (_, _, b) = req(h.port, "GET", "/api/panes", &host, Some(&cookie), None);
    assert_eq!(json(&b)["error"]["kind"], "not_installed");
}

#[test]
fn refuses_non_loopback_listen() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["hub", "--state-dir"])
        .arg(dir.path())
        .args(["--herdr-session", "demo", "--listen", "0.0.0.0:0"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("loopback"));
}

#[test]
fn long_socket_path_gives_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let long = dir.path().join("x".repeat(120));
    let out = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["hub", "--state-dir"])
        .arg(dir.path())
        .args(["--herdr-session", "demo", "--socket"])
        .arg(long.join("hub.sock"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("too long"));
}

#[test]
fn daemon_line_limit_is_per_line_not_per_connection() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    let dir = tempfile::tempdir().unwrap();
    let _h = start(dir.path(), "demo");
    let mut s = UnixStream::connect(dir.path().join("hub.sock")).unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    // Send well over 1 MiB in total across many small requests on one connection.
    let mut line = String::new();
    for _ in 0..70_000 {
        s.write_all(b"{\"op\":\"overview\"}\n").unwrap();
        line.clear();
        r.read_line(&mut line).unwrap();
        assert!(line.contains("\"ok\":true"), "{line}");
    }
    // A single oversized line is rejected with an error.
    let big = format!("{{\"op\":\"{}\"}}\n", "x".repeat(1 << 20));
    s.write_all(big.as_bytes()).unwrap();
    line.clear();
    r.read_line(&mut line).unwrap();
    assert!(line.contains("exceeds"), "{line}");
}

/// Create a project and workstream; return the workstream ID.
fn workstream(h: &Hub, cookie: &str) -> String {
    let host = format!("127.0.0.1:{}", h.port);
    let c = Some(cookie);
    let (_, _, b) = req(
        h.port,
        "POST",
        "/api/projects",
        &host,
        c,
        Some(r#"{"name":"P"}"#),
    );
    let pid = json(&b)["project"]["id"].as_str().unwrap().to_string();
    let (_, _, b) = req(
        h.port,
        "POST",
        &format!("/api/projects/{pid}/workstreams"),
        &host,
        c,
        Some(r#"{"name":"W"}"#),
    );
    json(&b)["workstream"]["id"].as_str().unwrap().to_string()
}

/// Launch and poll until the run leaves `launching`.
fn launch(h: &Hub, cookie: &str, ws: &str, cwd: &str) -> (u16, serde_json::Value) {
    let host = format!("127.0.0.1:{}", h.port);
    let body = serde_json::json!({ "cwd": cwd }).to_string();
    let (st, _, b) = req(
        h.port,
        "POST",
        &format!("/api/workstreams/{ws}/runs"),
        &host,
        Some(cookie),
        Some(&body),
    );
    let mut v = json(&b);
    if st != 200 {
        return (st, v);
    }
    let id = v["run"]["id"].as_str().unwrap().to_string();
    assert_eq!(v["run"]["status"], "launching");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (_, _, b) = req(h.port, "GET", "/api/runs", &host, Some(cookie), None);
        let runs = json(&b);
        let run = runs["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id.as_str())
            .unwrap()
            .clone();
        if run["status"] != "launching" {
            v["run"] = run;
            return (st, v);
        }
        assert!(Instant::now() < deadline, "launch never finished");
        std::thread::sleep(Duration::from_millis(50));
    }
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
    assert!(
        calls.contains("demo tab create --workspace w1 --cwd"),
        "{calls}"
    );
    assert!(
        calls.contains(&format!("agent start {id} --kind claude --pane w1:p9")),
        "{calls}"
    );

    // The run and its ID survive a restart.
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h2 = start(dir.path(), "demo");
    let cookie2 = login(&h2);
    let host2 = format!("127.0.0.1:{}", h2.port);
    let (_, _, b) = req(h2.port, "GET", "/api/runs", &host2, Some(&cookie2), None);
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
    let (_, _, b) = req(h.port, "GET", "/api/runs", &host, Some(&cookie), None);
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
