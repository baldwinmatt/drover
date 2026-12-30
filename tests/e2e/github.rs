use crate::common::*;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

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
    let artifacts = get(&h, &cookie, "/api/artifacts");
    let watch = |repository: &str| {
        artifacts["artifact_data"]["watches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["repository"] == repository)
            .unwrap()
    };
    assert_eq!(watch("example/a")["health_code"], serde_json::Value::Null);
    assert_eq!(watch("example/b")["health_code"], "timeout");
    assert_eq!(
        watch("example/b")["error"],
        "GitHub did not respond in time"
    );
}

#[test]
fn loopback_github_fixtures_bypass_ambient_proxies() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fixture = std::thread::spawn(move || {
        // Covers the hub's startup, which can take many seconds under load.
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // macOS hands the listener's non-blocking flag to the accepted socket.
                    stream.set_nonblocking(false).unwrap();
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
pub(crate) fn github_health_fixture() -> (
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

pub(crate) fn github_response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Synthetic proof: typed failure and recovery per state, no credential configured.
#[test]
fn github_watch_health_reports_fixed_codes_and_logs_transitions_not_the_ledger() {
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
        // A failure code already logged stays out of the log for 15 minutes, with its recovery.
        if current == Some(code) {
            expected.push("ok".into());
        } else if !expected.iter().any(|logged| logged == code) {
            expected.push(code.to_string());
            expected.push("ok".into());
        }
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
    let in_ledger = ledger["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "github_watch_health")
        .count();
    assert_eq!(
        in_ledger, 0,
        "transient health stays out of the ledger: {ledger}"
    );
    assert!(!ledger.to_string().contains(secret));
    let log = std::fs::read_to_string(dir.path().join("state/hub.log")).expect("hub.log");
    let logged: Vec<String> = log
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|l| l["event"] == "github_watch_health")
        .map(|l| l["code"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        logged, expected,
        "the log holds the health transitions: {log}"
    );
    assert!(!log.contains(secret), "no provider text in the log: {log}");
}

/// A GitHub that answers only while `gate` is free.
fn counting_github(
    gate: std::sync::Arc<std::sync::Mutex<()>>,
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
            let gate = gate.clone();
            std::thread::spawn(move || {
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = [0; 4096];
                let _ = stream.read(&mut request);
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                drop(gate.lock());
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
    let gate = std::sync::Arc::new(std::sync::Mutex::new(()));
    let (base, _hits) = counting_github(gate.clone(), "404 Not Found");
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("P").unwrap();
    drop(store);
    let h = start_with(dir.path(), "demo", &[("DROVER_GITHUB_API_BASE", &base)]);
    let cookie = login(&h);
    let unanswered = gate.lock().unwrap();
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
    // Had the add waited, GitHub's silence would already show as a failed check.
    let card = get(&h, &cookie, "/api/artifacts")["artifact_data"]["watches"][0].clone();
    assert!(
        card["health_code"].is_null(),
        "add waited for GitHub: {card}"
    );
    drop(unanswered);
    wait_for_health(&h, &cookie, "no_credential");
}

/// Synthetic proof: repeated adds are throttled per repository, and a manual refresh
/// pressed too quickly on a failing watch returns the current state without another request.
#[test]
fn repeat_adds_and_quick_refreshes_do_not_hammer_github() {
    let (base, hits) = counting_github(Default::default(), "404 Not Found");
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
