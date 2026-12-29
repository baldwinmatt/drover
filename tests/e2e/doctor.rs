use crate::common::*;
use crate::remote::{launched_snapshot, remote, wait_host, FAKE_SSH};
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn web_doctor_uses_the_existing_remote_spoke_route_and_checks_all_supported_clis() {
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
    for cli in ["claude", "codex", "opencode"] {
        assert!(checks
            .iter()
            .any(|row| row["check"] == format!("{cli} version")));
        assert!(checks
            .iter()
            .any(|row| row["check"] == format!("{cli} authentication")));
    }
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
            // --fix adds the standing MCP entry under HOME.
            .env("HOME", dir.path())
            .env_remove("CLAUDE_CONFIG_DIR")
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
