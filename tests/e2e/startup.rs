use crate::common::*;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn a_panicking_readiness_check_reaps_its_child() {
    let child = Command::new("sleep")
        .arg("30")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id() as libc::pid_t;
    let _ = std::panic::catch_unwind(move || {
        let _child = ChildGuard(child);
        panic!("synthetic readiness deadline");
    });
    // Always clean up even when verifying the unguarded, failing harness.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    if alive {
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
        }
    }
    assert!(!alive, "startup panic left its child alive");
}

#[test]
fn permission_fault_modes_are_restored_after_a_panic() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let before = std::fs::metadata(path).unwrap().permissions();
    let _ = std::panic::catch_unwind(|| {
        let _restore = ReadOnlyDirectory::new(path);
        panic!("synthetic partial-write assertion");
    });
    let after = std::fs::metadata(path).unwrap().permissions().mode();
    std::fs::set_permissions(path, before.clone()).unwrap();
    assert_eq!(
        after,
        before.mode(),
        "panic left checkout permissions changed"
    );
}

#[test]
fn hub_and_spoke_survive_descriptor_exhaustion_and_accept_after_resources_return() {
    use std::os::unix::net::UnixStream;
    let mut failures = Vec::new();
    for spoke_mode in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("accept-errors");
        let env = [
            ("TEST_NOFILE_LIMIT", "48"),
            ("TEST_STDERR_LOG", log.to_str().unwrap()),
        ];
        let mut hub = None;
        let mut spoke = None;
        let (socket, child) = if spoke_mode {
            spoke = Some(start_spoke(dir.path(), &env));
            let spoke = spoke.as_mut().unwrap();
            (spoke.socket.clone(), &mut spoke.child)
        } else {
            hub = Some(start_with(dir.path(), "demo", &env));
            (hub_socket(dir.path()), &mut hub.as_mut().unwrap().child)
        };
        let mut connections = Vec::new();
        for _ in 0..80 {
            match UnixStream::connect(&socket) {
                Ok(stream) => connections.push(stream),
                Err(_) => break,
            }
        }
        std::thread::sleep(Duration::from_millis(300));
        if child.try_wait().unwrap().is_some() {
            failures.push(format!(
                "{} exited after descriptor exhaustion ({} held connections): {}",
                if spoke_mode { "spoke" } else { "hub" },
                connections.len(),
                std::fs::read_to_string(&log).unwrap_or_default()
            ));
            continue;
        }
        drop(connections);
        std::thread::sleep(Duration::from_millis(1200));
        // The kernel keeps the closed connections queued, so the daemon drains
        // them in a burst and can hit the limit again. On macOS an accept(2)
        // that fails with EMFILE also discards the connection at the head of
        // the queue, which can be this probe. Probe until one is answered.
        let request = if spoke_mode {
            r#"{"op":"hello"}"#
        } else {
            r#"{"op":"overview"}"#
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut attempts = Vec::new();
        loop {
            let reply = (|| -> Result<String, String> {
                let mut probe = UnixStream::connect(&socket).map_err(|e| e.to_string())?;
                probe
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .map_err(|e| e.to_string())?;
                writeln!(probe, "{request}").map_err(|e| e.to_string())?;
                let mut line = String::new();
                std::io::BufRead::read_line(&mut std::io::BufReader::new(probe), &mut line)
                    .map_err(|e| e.to_string())?;
                let value: serde_json::Value =
                    serde_json::from_str(&line).map_err(|e| format!("{e}: {line:?}"))?;
                if value["ok"] == true {
                    Ok(line)
                } else {
                    Err(line)
                }
            })();
            match reply {
                Ok(_) => break,
                Err(error) => attempts.push(error),
            }
            assert!(
                Instant::now() < deadline,
                "{} never answered after resources returned: {attempts:?}",
                if spoke_mode { "spoke" } else { "hub" }
            );
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "daemon exited while recovering: {attempts:?}"
        );
        #[cfg(target_os = "linux")]
        {
            use std::io::BufRead;
            let stderr = std::io::BufReader::new(std::fs::File::open(log).unwrap());
            let errors = stderr
                .lines()
                .map_while(Result::ok)
                .filter(|line| line.contains("Unix socket accept failed"))
                .take(8)
                .count();
            assert!(
                (1..8).contains(&errors),
                "expected bounded accept failures during exhaustion, got {errors}"
            );
        }
        drop(hub);
        drop(spoke);
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn two_hubs_on_one_host_keep_independent_browser_sessions() {
    let first_dir = tempfile::tempdir().unwrap();
    let second_dir = tempfile::tempdir().unwrap();
    let first = start(first_dir.path(), "demo");
    let second = start(second_dir.path(), "demo");
    let mut cookies = std::collections::BTreeMap::new();
    for hub in [&first, &second] {
        let cookie = login(hub);
        let (name, value) = cookie.split_once('=').unwrap();
        cookies.insert(name.to_owned(), value.to_owned());
    }
    let cookie = cookies
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ");
    for hub in [&first, &second] {
        let host = format!("127.0.0.1:{}", hub.port);
        let (status, _, body) = req(hub.port, "GET", "/api/session", &host, Some(&cookie), None);
        assert_eq!(status, 200);
        assert_eq!(json(&body)["authenticated"], true, "hub on {}", hub.port);
    }
}

#[test]
fn hub_start_uses_the_childs_ephemeral_listen_port() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let state = dir.path().join("hub");
    let injection = if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    };
    let env = [
        (injection, shim.to_str().unwrap()),
        ("TEST_REQUIRE_EPHEMERAL_LISTEN", "1"),
    ];
    let first = start_with(&state, "demo", &env);
    assert_ne!(first.port, 0);
    login(&first);
    drop(first);
    let second = start_with(&state, "demo", &env);
    assert_ne!(second.port, 0);
    login(&second);
}

#[test]
fn loopback_host_headers_match_the_supported_listen_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let hub = start(dir.path(), "demo");
    for host in [
        "127.0.0.2:8080",
        "LOCALHOST:8080",
        "localhost.:8080",
        "[0:0:0:0:0:0:0:1]:8080",
    ] {
        assert_eq!(req(hub.port, "GET", "/", host, None, None).0, 200, "{host}");
    }
    for host in [
        "128.0.0.1",
        "localhost.example",
        "[::2]:8080",
        "[::1]suffix",
        "[::1]junk:8080",
        "[::1].:8080",
        "[::1]evil.com:8080",
    ] {
        assert_eq!(req(hub.port, "GET", "/", host, None, None).0, 403, "{host}");
    }
}

#[test]
fn state_changing_requests_must_come_from_the_hubs_own_origin() {
    // F2b #6: a credentialed no-cors POST from another port must not run.
    let dir = tempfile::tempdir().unwrap();
    let hub = start(dir.path(), "demo");
    let session = login(&hub);
    let host = format!("localhost:{}", hub.port);
    let own_origin = format!("http://{host}");
    let status = |extra: &[(&str, &str)]| {
        req_with(
            hub.port,
            "POST",
            "/api/runs/run_missing/restore",
            &host,
            Some(&session),
            None,
            extra,
        )
        .0
    };
    for foreign in [
        vec![("Origin", "http://localhost:3000")],
        vec![("Origin", "null")],
        vec![("Origin", "http://evil.example")],
        vec![("Sec-Fetch-Site", "same-site")],
        vec![("Sec-Fetch-Site", "cross-site")],
        vec![
            ("Origin", own_origin.as_str()),
            ("Sec-Fetch-Site", "same-site"),
        ],
    ] {
        assert_eq!(status(&foreign), 403, "{foreign:?}");
    }
    for own in [
        vec![],
        vec![("Origin", own_origin.as_str())],
        vec![("Sec-Fetch-Site", "same-origin")],
        vec![("Sec-Fetch-Site", "none")],
    ] {
        assert_ne!(status(&own), 403, "{own:?}");
    }
    // Sign-in is a state change too.
    let (login_status, _, _) = req_with(
        hub.port,
        "POST",
        "/api/login",
        &host,
        None,
        Some(&format!(r#"{{"token":"{}"}}"#, hub.token)),
        &[("Origin", "http://localhost:3000")],
    );
    assert_eq!(login_status, 403);
    // Reads are unaffected.
    let (read, _, _) = req_with(
        hub.port,
        "GET",
        "/api/overview",
        &host,
        Some(&session),
        None,
        &[("Origin", "http://localhost:3000")],
    );
    assert_eq!(read, 200);
}

#[test]
fn every_response_forbids_framing() {
    // F2b #14.
    let dir = tempfile::tempdir().unwrap();
    let hub = start(dir.path(), "demo");
    let session = login(&hub);
    let host = format!("127.0.0.1:{}", hub.port);
    for (path, cookie, host) in [
        ("/", None, host.as_str()),
        ("/api/overview", None, host.as_str()),
        ("/api/overview", Some(session.as_str()), host.as_str()),
        ("/", None, "evil.example"),
    ] {
        let (_, head, _) = req(hub.port, "GET", path, host, cookie, None);
        assert!(head.contains("x-frame-options: deny"), "{path}: {head}");
        assert!(
            head.contains("content-security-policy: frame-ancestors 'none'"),
            "{path}: {head}"
        );
    }
}

#[test]
fn a_same_named_cookie_planted_with_another_path_cannot_lock_the_owner_out() {
    // F2b #7: browsers list the longer Path first; any live session must do.
    let dir = tempfile::tempdir().unwrap();
    let hub = start(dir.path(), "demo");
    let session = login(&hub);
    let name = session.split_once('=').unwrap().0;
    let planted = format!("{name}=planted; {session}");
    let (status, _, body) = req(
        hub.port,
        "GET",
        "/api/overview",
        "localhost",
        Some(&planted),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, _) = req(
        hub.port,
        "GET",
        "/api/overview",
        "localhost",
        Some(&format!("{name}=planted")),
        None,
    );
    assert_eq!(status, 401);
}

#[test]
fn session_cookie_authenticates_alongside_other_cookie_bytes_and_headers() {
    let dir = tempfile::tempdir().unwrap();
    let hub = start(dir.path(), "demo");
    let session = login(&hub);
    for cookies in [
        format!("other=é; {session}"),
        format!("other=value\r\nCookie: {session}"),
    ] {
        let (status, _, body) = req(
            hub.port,
            "GET",
            "/api/overview",
            "localhost",
            Some(&cookies),
            None,
        );
        assert_eq!(status, 200, "{cookies:?}: {body}");
    }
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
    let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
    command.args(["hub", "--state-dir"]).arg(dir.path()).args([
        "--herdr-session",
        "demo",
        "--listen",
        "0.0.0.0:0",
    ]);
    let stderr = failed_start_stderr(&mut command, "non-loopback hub");
    assert!(stderr.contains("loopback"), "{stderr}");
}

#[test]
fn a_bad_registry_refuses_hub_start_and_doctor_names_the_line() {
    let dir = tempfile::tempdir().unwrap();
    let bad =
        "[[projects]]\nid = \"p1\"\nname = \"A\"\n\n[[projects]]\nid = \"p1\"\nname = \"B\"\n";
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    let registry = registry_file(dir.path());
    std::fs::write(&registry, bad).unwrap();
    let mut hub = Command::new(env!("CARGO_BIN_EXE_drover"));
    hub.args(["hub", "--state-dir"]).arg(dir.path()).args([
        "--listen",
        "127.0.0.1:0",
        "--herdr-session",
        "demo",
        "--herdr-bin",
        FAKE_HERDR,
    ]);
    let stderr = failed_start_stderr(&mut hub, "hub with a duplicate registry id");
    assert!(stderr.contains("registry.toml:5"), "{stderr}");
    assert!(stderr.contains("duplicate projects id `p1`"), "{stderr}");
    assert_eq!(std::fs::read_to_string(&registry).unwrap(), bad);
    let checks = doctor_output(&["--state-dir", dir.path().to_str().unwrap()]);
    let check = diagnostic(&checks, "registry file");
    assert_eq!(check["outcome"], "fail", "{check}");
    assert!(
        check["detail"]
            .as_str()
            .unwrap()
            .contains("registry.toml:5"),
        "{check}"
    );
}

#[test]
fn a_bad_config_toml_refuses_hub_start_and_doctor_names_the_line() {
    let dir = tempfile::tempdir().unwrap();
    let bad = "[restart]\nherdr_session = \"x\"\ncolour = 1\n";
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    let config = dir.path().join("config").join("config.toml");
    std::fs::write(&config, bad).unwrap();
    let mut hub = Command::new(env!("CARGO_BIN_EXE_drover"));
    hub.args(["hub", "--state-dir"]).arg(dir.path()).args([
        "--listen",
        "127.0.0.1:0",
        "--herdr-bin",
        FAKE_HERDR,
    ]);
    let stderr = failed_start_stderr(&mut hub, "hub with an unknown config key");
    assert!(stderr.contains("config.toml:3"), "{stderr}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), bad);
    let checks = doctor_output(&["--state-dir", dir.path().to_str().unwrap()]);
    let check = diagnostic(&checks, "configuration files");
    assert_eq!(check["outcome"], "fail", "{check}");
    assert!(
        check["detail"].as_str().unwrap().contains("config.toml:3"),
        "{check}"
    );
}

/// A one-directory install: state, ledger and config directly in `root`.
fn legacy_install(root: &std::path::Path) -> String {
    let mut store = drover::state::Store::open(root.join("state.json")).unwrap();
    let project = store.create_project("Legacy project").unwrap();
    store.create_workstream(&project.id, "Legacy work").unwrap();
    let mut document = drover::settings::Document::default();
    document.config.defaults.agent_kind = drover::state::AgentKind::Research;
    std::fs::write(
        root.join("config.json"),
        serde_json::to_vec(&document).unwrap(),
    )
    .unwrap();
    project.id
}

fn doctor_fix(root: &std::path::Path, extra: &[&str]) -> (bool, String, serde_json::Value) {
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
            "--state-dir",
        ])
        .arg(root)
        // --fix adds the standing MCP entry under HOME.
        .env("HOME", root)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env(
            "PATH",
            synthetic_authentication_path(authentication.path(), &[]),
        )
        .args(extra)
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        serde_json::from_slice(&output.stdout).unwrap_or(serde_json::Value::Null),
    )
}

#[test]
fn the_hub_refuses_a_legacy_layout_and_names_the_migration() {
    let dir = tempfile::tempdir().unwrap();
    legacy_install(dir.path());
    let before = std::fs::read(dir.path().join("state.json")).unwrap();
    let mut hub = Command::new(env!("CARGO_BIN_EXE_drover"));
    hub.args(["hub", "--state-dir"]).arg(dir.path()).args([
        "--listen",
        "127.0.0.1:0",
        "--herdr-bin",
        FAKE_HERDR,
    ]);
    let stderr = failed_start_stderr(&mut hub, "hub on a legacy layout");
    assert!(stderr.contains("drover doctor --fix --yes"), "{stderr}");
    assert_eq!(
        std::fs::read(dir.path().join("state.json")).unwrap(),
        before
    );
    assert!(!dir.path().join("state").exists(), "nothing was created");
}

#[test]
fn doctor_migrates_the_legacy_layout_only_with_yes_and_then_the_hub_starts() {
    let dir = tempfile::tempdir().unwrap();
    let project = legacy_install(dir.path());
    let root = dir.path();
    // Plain doctor reports it and creates nothing.
    let (ok, _, checks) = doctor_fix(root, &[]);
    assert!(!ok);
    let found = diagnostic(&checks, "legacy data layout");
    assert_eq!(found["outcome"], "fail", "{found}");
    assert!(found["detail"]
        .as_str()
        .unwrap()
        .contains("doctor --fix --yes"));
    assert!(!root.join("config").exists());
    // Without --yes it is skipped; with --dry-run it prints the steps.
    let (_, stderr, _) = doctor_fix(root, &["--fix"]);
    assert!(stderr.contains("skipped, needs --yes"), "{stderr}");
    assert!(!root.join("config").exists());
    let (_, stderr, _) = doctor_fix(root, &["--fix", "--yes", "--dry-run"]);
    assert!(stderr.contains("would run: create "), "{stderr}");
    assert!(stderr.contains("would run: retire "), "{stderr}");
    assert!(!root.join("config").exists() && root.join("state.json").exists());
    // --fix --yes migrates and the re-check is clean.
    let (ok, stderr, checks) = doctor_fix(root, &["--fix", "--yes"]);
    assert!(
        stderr.contains("migrated; the legacy files are kept at"),
        "{stderr}"
    );
    assert!(
        checks
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["check"] != "legacy data layout"),
        "{checks}"
    );
    let _ = ok;
    let registry = std::fs::read_to_string(registry_file(root)).unwrap();
    assert!(registry.contains("Legacy project"), "{registry}");
    assert!(root.join("config/settings.toml").is_file());
    assert!(state_file(root).is_file());
    assert!(ledger_file(root).is_file());
    assert!(!root.join("state.json").exists(), "retired, not deleted");
    let retired: Vec<_> = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().contains(".migrated-"))
        .collect();
    assert_eq!(retired.len(), 1);
    assert!(retired[0].join("MIGRATED.txt").is_file());
    assert!(retired[0].join("state.json").is_file(), "the backup stays");
    // A rerun does nothing.
    let (_, stderr, _) = doctor_fix(root, &["--fix", "--yes"]);
    assert!(!stderr.contains("migrated"), "{stderr}");
    // The hub starts on the new tiers and sees the migrated project.
    let h = start(root, "demo");
    let cookie = login(&h);
    let overview = get(&h, &cookie, "/api/overview");
    assert_eq!(overview["projects"][0]["id"], project);
    assert_eq!(overview["projects"][0]["name"], "Legacy project");
}

#[test]
fn xdg_variables_and_the_override_root_select_the_tiers() {
    // Short paths: the default tier holds the hub socket.
    let short = || {
        tempfile::Builder::new()
            .prefix("dx")
            .tempdir_in("/tmp")
            .unwrap()
    };
    let home = short();
    let xdg = short();
    let run = |envs: &[(&str, &std::path::Path)], args: &[&str]| {
        let authentication = synthetic_authentication();
        let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
        command
            .current_dir(home.path())
            .env("HOME", home.path())
            .env(
                "PATH",
                synthetic_authentication_path(authentication.path(), &[]),
            )
            .env("FAKE_HERDR_WORKSPACES", home.path().join("workspaces.json"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("DROVER_STATE_DIR");
        for (key, value) in envs {
            command.env(key, value);
        }
        command
            .args(["hub"])
            .args(args)
            .args([
                "--listen",
                "127.0.0.1:0",
                "--herdr-session",
                "demo",
                "--herdr-bin",
                FAKE_HERDR,
            ])
            .stdout(Stdio::piped());
        let mut child = ChildGuard(command.spawn().unwrap());
        let mut banner = std::io::BufReader::new(child.stdout.take().unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let line = read_line_with_timeout(
                &mut banner,
                deadline.saturating_duration_since(Instant::now()),
            )
            .unwrap_or_else(|e| panic!("hub banner for {envs:?} {args:?}: {e}"));
            if line.trim().starts_with("login token:") {
                return;
            }
        }
    };
    // No flag and no variables: ~/.config, ~/.local/state, ~/.local/share.
    run(&[], &[]);
    assert!(home.path().join(".config/drover/registry.toml").is_file());
    assert!(
        home.path().join(".local/state/drover/state.json").is_file()
            || home.path().join(".local/state/drover/auth-token").is_file()
    );
    assert!(
        !home.path().join("drover-data").exists(),
        "never the working directory"
    );
    // XDG variables relocate each tier.
    run(
        &[
            ("XDG_CONFIG_HOME", &xdg.path().join("c")),
            ("XDG_STATE_HOME", &xdg.path().join("s")),
            ("XDG_DATA_HOME", &xdg.path().join("d")),
        ],
        &[],
    );
    assert!(xdg.path().join("c/drover/registry.toml").is_file());
    assert!(xdg.path().join("s/drover/auth-token").is_file());
    assert!(xdg.path().join("d/drover").is_dir());
    // An override root beats the variables and holds all three tiers.
    let root = short();
    run(
        &[("XDG_CONFIG_HOME", &xdg.path().join("other"))],
        &["--state-dir", root.path().to_str().unwrap()],
    );
    assert!(root.path().join("config/registry.toml").is_file());
    assert!(root.path().join("state/auth-token").is_file());
    assert!(root.path().join("share").is_dir());
    assert!(!xdg.path().join("other").exists());
    // DROVER_STATE_DIR is the same override root.
    let env_root = short();
    run(&[("DROVER_STATE_DIR", env_root.path())], &[]);
    assert!(env_root.path().join("config/registry.toml").is_file());
}

#[test]
fn long_socket_path_gives_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let long = dir.path().join("x".repeat(120));
    let out = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["hub", "--state-dir"])
        .arg(dir.path())
        .args(["--herdr-session", "demo", "--socket"])
        .arg(hub_socket(&long))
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
    let mut s = UnixStream::connect(hub_socket(dir.path())).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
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

#[test]
fn daemon_replies_after_client_half_closes() {
    let dir = tempfile::tempdir().unwrap();
    let _hub = start(dir.path(), "demo");
    let mut stream = std::os::unix::net::UnixStream::connect(hub_socket(dir.path())).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(b"{\"op\":\"panes\"}\n").unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(!reply.is_empty(), "hub closed without replying");
    assert_eq!(json(&reply)["ok"], true, "{reply}");
}

#[test]
fn explicitly_selected_state_directories_keep_existing_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let hub_state = dir.path().join("hub");
    let spoke_state = dir.path().join("spoke");
    let expected_modes = [&hub_state, &spoke_state].map(|state| {
        std::fs::create_dir(state).unwrap();
        std::fs::set_permissions(state, std::fs::Permissions::from_mode(0o2755)).unwrap();
        // Some macOS filesystems clear setgid during chmod for an unprivileged owner.
        let mode = std::fs::metadata(state).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode & 0o777, 0o755);
        mode
    });
    let _hub = start(&hub_state, "demo");
    let _spoke = start_spoke(&spoke_state, &[]);
    for (state, expected) in [&hub_state, &spoke_state].into_iter().zip(expected_modes) {
        assert_eq!(
            std::fs::metadata(state).unwrap().permissions().mode() & 0o7777,
            expected,
            "{}",
            state.display()
        );
    }
}

#[test]
fn unsupported_state_lock_is_not_reported_as_an_existing_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let injection = if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    };
    for mode in ["hub", "spoke"] {
        let state = dir.path().join(mode);
        let mut child = ChildGuard(
            Command::new(env!("CARGO_BIN_EXE_drover"))
                .args([mode, "--state-dir"])
                .arg(&state)
                .env(injection, &shim)
                .env("TEST_FAIL_FLOCK", "1")
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        wait_until("daemon state lock failure", || {
            child.try_wait().unwrap().is_some()
        });
        assert!(!child.try_wait().unwrap().unwrap().success());
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert!(
            stderr.contains("locking") && stderr.contains(state.to_str().unwrap()),
            "{stderr}"
        );
        assert!(!stderr.contains("already using"), "{stderr}");
        // F2b #23: the failure names the flock requirement and a remedy.
        assert!(
            stderr.contains("flock") && stderr.contains("local --state-dir"),
            "{stderr}"
        );
    }
}

#[test]
fn a_filesystem_without_socket_hard_links_gets_an_actionable_startup_error() {
    // F2b #24: publishing needs link(2); say so instead of a bare EPERM.
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let injection = if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    };
    let state = dir.path().join("hub");
    let output = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["hub", "--state-dir"])
        .arg(&state)
        .env(injection, &shim)
        .env("TEST_FAIL_LINK", "1")
        .stdout(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("publishing")
            && stderr.contains("hard link")
            && stderr.contains("--socket"),
        "{stderr}"
    );
}

#[test]
fn a_second_spoke_names_the_socket_conflict_as_a_spoke() {
    let dir = tempfile::tempdir().unwrap();
    let first = start_spoke(&dir.path().join("first"), &[]);
    let mut second = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["spoke", "--state-dir"])
            .arg(dir.path().join("second"))
            .arg("--socket")
            .arg(&first.socket)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    wait_until("second spoke to refuse", || {
        second.try_wait().unwrap().is_some()
    });
    assert!(!second.try_wait().unwrap().unwrap().success());
    let mut stderr = String::new();
    second
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        stderr.contains("a spoke is already listening on"),
        "{stderr}"
    );
}

#[test]
fn second_hub_refusal_does_not_mutate_a_live_launch() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_TAB_DELAY", "10"),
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
    assert_eq!(run["run"]["status"], "launching");
    wait_until("launching tab", || count(&log, "tab create") == 1);
    let state = std::fs::read(state_file(dir.path())).unwrap();
    let ledger = std::fs::read(ledger_file(dir.path())).unwrap();
    let mut second = Command::new(env!("CARGO_BIN_EXE_drover"));
    second
        .args(["hub", "--state-dir"])
        .arg(dir.path())
        .arg("--socket")
        .arg(dir.path().join("second.sock"))
        .args([
            "--listen",
            "127.0.0.1:0",
            "--herdr-session",
            "demo",
            "--herdr-bin",
            FAKE_HERDR,
        ]);
    let stderr = failed_start_stderr(&mut second, "second hub with a different socket");
    assert!(stderr.contains("a hub daemon is already using"), "{stderr}");
    assert_eq!(std::fs::read(state_file(dir.path())).unwrap(), state);
    assert_eq!(std::fs::read(ledger_file(dir.path())).unwrap(), ledger);
}

#[test]
fn state_files_are_private_under_umask_022() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("hub");
    let h = start_with(&dir, "demo", &[("TEST_UMASK_022", "1")]);
    let c = login(&h);
    workstream(&h, &c);
    assert_eq!(
        std::fs::metadata(state_file(&dir))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[test]
fn spoke_socket_is_private_at_bind_and_state_directory_is_private() {
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
    let shim = filesystem_fault_shim(dir.path());
    for role in ["spoke", "hub"] {
        let state = dir.path().join(role);
        let socket = shared.join(format!("{role}.sock"));
        let log = dir.path().join(format!("{role}.bind-modes"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
        command
            .args([role, "--state-dir"])
            .arg(&state)
            .arg("--socket")
            .arg(&socket)
            .args(["--herdr-bin", FAKE_HERDR, "--herdr-session", "demo"])
            .env(
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                &shim,
            )
            .env("TEST_SOCKET_BIND_MODE_LOG", &log)
            .stdout(Stdio::null());
        if role == "hub" {
            command.args(["--listen", "127.0.0.1:0"]);
        }
        // SAFETY: only the child changes its umask before exec.
        unsafe {
            command.pre_exec(|| {
                libc::umask(0);
                Ok(())
            });
        }
        let mut child = ChildGuard(command.spawn().unwrap());
        wait_until("private socket publication", || {
            assert!(
                child.try_wait().unwrap().is_none(),
                "{role} exited during startup"
            );
            socket.exists()
        });
        let modes = std::fs::read_to_string(log).unwrap();
        assert!(!modes.is_empty());
        for line in modes.lines() {
            let modes: Vec<_> = line
                .split_whitespace()
                .map(|v| u32::from_str_radix(v, 8).unwrap())
                .collect();
            assert!(
                modes[0] & 0o077 == 0 || modes[1] & 0o077 == 0,
                "{role} socket exposed during bind: {line}"
            );
        }
        assert_eq!(
            std::fs::metadata(socket).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(state).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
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
