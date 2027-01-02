use crate::common::*;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

// ---- remote hosts: hub, SSH relay and spoke ---------------------------------

pub(crate) const FAKE_SSH: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-ssh.sh");

#[test]
fn spoke_readiness_waits_for_identity_commit_and_hello() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let state = dir.path().join("spoke");
    let identity = state.join("spoke-id");
    let injection = if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    };
    std::thread::scope(|scope| {
        let (ready, result) = std::sync::mpsc::channel();
        let identity = &identity;
        scope.spawn(move || {
            let spoke = start_spoke(
                &state,
                &[
                    (injection, shim.to_str().unwrap()),
                    ("TEST_HOLD_RENAME", identity.to_str().unwrap()),
                ],
            );
            ready.send(spoke).ok();
        });
        wait_until("spoke identity rename paused", || {
            identity.with_extension("entered").exists()
        });
        let early = result.recv_timeout(Duration::from_millis(250));
        std::fs::write(identity.with_extension("release"), "").unwrap();
        assert!(
            matches!(early, Err(std::sync::mpsc::RecvTimeoutError::Timeout)),
            "spoke was reported ready before its identity was committed"
        );
        let spoke = result.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            spoke_rpc(&spoke, serde_json::json!({"op":"hello"}))["data"]["spoke_id"].is_string()
        );
    });
}

/// A hub with one remote host `linux`, reached through the fake ssh.
pub(crate) fn start_remote_hub(dir: &std::path::Path, spoke: &Spoke, env: &[(&str, &str)]) -> Hub {
    std::fs::create_dir_all(dir).unwrap();
    let extra: Vec<String> = [
        "--host",
        "linux=fakehost",
        "--ssh-bin",
        FAKE_SSH,
        "--remote-drover",
        env!("CARGO_BIN_EXE_drover"),
        "--spoke-socket",
        spoke.socket.to_str().unwrap(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    start_args(dir, "demo", FAKE_HERDR, env, &extra)
}

pub(crate) fn host_view(h: &Hub, cookie: &str, id: &str) -> serde_json::Value {
    get(h, cookie, "/api/hosts")["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == id)
        .unwrap()
        .clone()
}

pub(crate) fn wait_host(h: &Hub, cookie: &str, what: &str, f: impl Fn(&serde_json::Value) -> bool) {
    wait_until(what, || f(&host_view(h, cookie, "linux")));
}

#[test]
fn stale_relay_pids_do_not_signal_an_unrelated_child() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = ChildGuard(Command::new("sleep").arg("30").spawn().unwrap());
    let pids = dir.path().join("pids");
    std::fs::write(&pids, child.id().to_string()).unwrap();
    cut_relays(&pids);
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        child.try_wait().unwrap().is_none(),
        "stale PID signalled an unrelated process"
    );
}

/// Cut every SSH connection the hub has opened so far.
pub(crate) fn cut_relays(pidfile: &std::path::Path) {
    for pid in std::fs::read_to_string(pidfile).unwrap_or_default().lines() {
        // A pidfile is historical evidence, not process identity. Refuse a PID
        // now occupied by anything other than this fixture's scoped relay.
        let command = Command::new("ps")
            .args(["-p", pid.trim(), "-o", "command="])
            .output()
            .unwrap();
        let command = String::from_utf8_lossy(&command.stdout);
        let fixture = pidfile.parent().unwrap().to_str().unwrap();
        if !command.contains(fixture)
            || !(command.contains(" relay --socket ") || command.contains("source-relay.py"))
        {
            continue;
        }
        Command::new("kill")
            .args(["-9", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .ok();
    }
}

pub(crate) fn remote_launch(
    h: &Hub,
    cookie: &str,
    ws: &str,
    cwd: &str,
) -> (u16, serde_json::Value) {
    post(
        h,
        cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd": cwd, "host": "linux"}).to_string(),
    )
}

/// Snapshot in which the launched pane `w1:p9` runs Claude Code.
pub(crate) fn launched_snapshot() -> &'static str {
    r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9","agent_status":"idle","agent":"claude","cwd":"/work"}]}}"#
}

/// A remote setup: spoke with its own fake Herdr log and snapshot.
pub(crate) struct Remote {
    pub(crate) spoke: Spoke,
    pub(crate) hub: Hub,
    pub(crate) cookie: String,
    pub(crate) spoke_log: std::path::PathBuf,
    pub(crate) panes: std::path::PathBuf,
    pub(crate) down: std::path::PathBuf,
    pub(crate) pids: std::path::PathBuf,
    // Stop child processes before removing their state and log files.
    pub(crate) _dir: tempfile::TempDir,
}

pub(crate) fn remote(spoke_env: &[(&str, &str)]) -> Remote {
    remote_with_hub_env(spoke_env, &[])
}

fn remote_with_hub_env(spoke_env: &[(&str, &str)], hub_env: &[(&str, &str)]) -> Remote {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let spoke_log = p.join("spoke-herdr.log");
    let panes = p.join("panes.json");
    let down = p.join("ssh-down");
    let pids = p.join("ssh-pids");
    write_pane_snapshot(&panes, launched_snapshot()).unwrap();
    let mut env = vec![
        ("FAKE_HERDR_LOG", spoke_log.to_str().unwrap()),
        ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
    ];
    env.extend_from_slice(spoke_env);
    let spoke = start_spoke(&p.join("spoke"), &env);
    let hub_log = p.join("hub-herdr.log");
    let mut environment = vec![
        ("FAKE_SSH_DOWN", down.to_str().unwrap()),
        ("FAKE_SSH_PIDFILE", pids.to_str().unwrap()),
        // The hub's own Herdr is a different, quiet one.
        ("FAKE_HERDR_LOG", hub_log.to_str().unwrap()),
    ];
    environment.extend_from_slice(hub_env);
    let hub = start_remote_hub(&p.join("hub"), &spoke, &environment);
    let cookie = login(&hub);
    Remote {
        _dir: dir,
        spoke,
        hub,
        cookie,
        spoke_log,
        panes,
        down,
        pids,
    }
}

#[test]
fn a_remote_launch_probes_the_exact_directory_it_launches() {
    // F2b #1: the preflight and the launch must name the same directory.
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let real = r._dir.path().to_str().unwrap().to_string();
    let (st, v) = remote_launch(&r.hub, &r.cookie, &ws, &format!("{real} "));
    assert_eq!(
        st, 400,
        "a trailing space must not probe the trimmed path: {v}"
    );
    assert!(
        v["error"].as_str().unwrap().contains(&format!("{real} ")),
        "{v}"
    );
    let (st, v) = remote_launch(&r.hub, &r.cookie, &ws, "relative/dir");
    assert_eq!(st, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("absolute"), "{v}");
    assert_eq!(count(&r.spoke_log, "tab create"), 0);
    assert_eq!(
        get(&r.hub, &r.cookie, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn a_launch_on_a_never_connected_host_reports_the_connection_failure() {
    // F2b #17: the connectivity reason, not "Herdr target is unverified".
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let down = p.join("ssh-down");
    std::fs::write(&down, "").unwrap();
    let spoke = start_spoke(&p.join("spoke"), &[]);
    let hub = start_remote_hub(
        &p.join("hub"),
        &spoke,
        &[("FAKE_SSH_DOWN", down.to_str().unwrap())],
    );
    let cookie = login(&hub);
    let ws = workstream(&hub, &cookie);
    let (st, v) = remote_launch(&hub, &cookie, &ws, p.to_str().unwrap());
    assert_eq!(st, 400, "{v}");
    let error = v["error"].as_str().unwrap();
    assert!(
        error.contains("not connected") && !error.contains("unverified"),
        "{v}"
    );
}

#[test]
fn a_remote_host_is_verified_and_a_run_launches_on_it() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected" && h["spoke_id"].is_string()
    });
    let host = host_view(&r.hub, &r.cookie, "linux");
    assert_eq!(host["target"], "fakehost");
    assert!(host["spoke_id"].as_str().unwrap().starts_with("spoke_"));
    assert_eq!(host["herdr_session"], "demo");
    assert_eq!(host["warning"], false);
    // The local host is listed too.
    assert_eq!(host_view(&r.hub, &r.cookie, "local")["state"], "connected");

    let ws = workstream(&r.hub, &r.cookie);
    // A connected spoke must reject a missing directory before creating a run.
    let (st, refused) = remote_launch(
        &r.hub,
        &r.cookie,
        &ws,
        r._dir.path().join("missing").to_str().unwrap(),
    );
    assert_eq!(st, 400, "{refused}");
    assert_eq!(count(&r.spoke_log, "tab create"), 0);
    assert_eq!(
        get(&r.hub, &r.cookie, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let (st, v) = remote_launch(&r.hub, &r.cookie, &ws, r._dir.path().to_str().unwrap());
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["run"]["host"], "linux");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("the run to start", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "running"
    });

    let run = run_view(&r.hub, &r.cookie, &id);
    assert_eq!(run["pane_id"], "w1:p9");
    assert_eq!(run["verification"]["state"], "verified", "{run}");

    // The hub and the spoke name each remote write the same way.
    let lines = |path: std::path::PathBuf| -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    let hub_lines = lines(r._dir.path().join("hub/state/hub.log"));
    let spoke_lines = lines(r._dir.path().join("spoke/spoke.log"));
    for step in ["prepare", "tab", "start"] {
        let action = format!("{id}:{step}");
        for (log, event) in [
            (&hub_lines, "remote_request"),
            (&spoke_lines, "spoke_request"),
        ] {
            assert!(
                log.iter()
                    .any(|l| l["event"] == event && l["action_id"] == action && l["run_id"] == id),
                "{event} {action}: {log:?}"
            );
        }
    }
    assert!(hub_lines
        .iter()
        .any(|l| l["event"] == "run_launched" && l["run_id"] == id && l["host"] == "linux"));
    // Neither log holds the checkout path, and the 2 s agent sync writes nothing.
    let checkout = r._dir.path().to_str().unwrap();
    for line in hub_lines.iter().chain(&spoke_lines) {
        let text = line.to_string();
        assert!(!text.contains(checkout), "{text}");
        assert!(
            !text.contains("agent-sync") && !text.contains("sync_agents"),
            "{text}"
        );
    }
    assert_eq!(run["verification"]["controls"][0], "focus");
    // The tab was made and Claude started by the spoke's Herdr, once.
    assert_eq!(count(&r.spoke_log, "tab create"), 1);
    assert_eq!(count(&r.spoke_log, &format!("agent start {id}")), 1);
    assert_eq!(count(&r._dir.path().join("hub-herdr.log"), "tab create"), 0);
    // Remote grouping goes through the spoke's workspace operations: the spoke's
    // Herdr created the workspace and nothing reached the hub's own Herdr.
    assert!(
        !run["detail"]
            .as_str()
            .unwrap()
            .contains("workspace grouping skipped"),
        "{run}"
    );
    assert_eq!(count(&r.spoke_log, "workspace create --cwd"), 1);
    assert_eq!(
        count(&r._dir.path().join("hub-herdr.log"), "workspace create"),
        0
    );
    assert_eq!(host_view(&r.hub, &r.cookie, "linux")["affected_runs"], 1);
    // Focus goes through the spoke.
    let (st, _) = post(&r.hub, &r.cookie, &format!("/api/runs/{id}/focus"), "");
    assert_eq!(st, 200);
    assert_eq!(count(&r.spoke_log, "agent focus w1:p9"), 1);
}

#[test]
fn an_unreachable_host_warns_once_per_outage_and_keeps_last_known_state() {
    let mut r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (_, v) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("the run to start", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "running"
    });

    // Cut the link and refuse reconnects.
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "the reconnect to be refused", |h| {
        h["state"] == "unreachable" && h["detail"].as_str().unwrap().contains("refused")
    });
    let host = host_view(&r.hub, &r.cookie, "linux");
    assert_eq!(host["warning"], true);
    assert_eq!(host["affected_runs"], 1);
    let outage = host["outage"].as_u64().unwrap();

    // The run keeps its last-known state with controls off, and refuses focus.
    let run = run_view(&r.hub, &r.cookie, &id);
    assert_eq!(run["status"], "running");
    assert_eq!(run["verification"]["state"], "unchecked");
    assert_eq!(run["verification"]["controls"].as_array().unwrap().len(), 0);
    let (st, e) = post(&r.hub, &r.cookie, &format!("/api/runs/{id}/focus"), "");
    assert_ne!(st, 200, "{e}");
    // A new launch is refused outright and creates no run.
    let (st, e) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    assert_ne!(st, 200);
    assert!(
        e["error"].as_str().unwrap().contains("not connected"),
        "{e}"
    );
    assert_eq!(count(&r.spoke_log, "tab create"), 1);

    // Dismissing clears the warning for this outage, and polling does not bring it back.
    let (st, _) = post(
        &r.hub,
        &r.cookie,
        "/api/hosts/linux/dismiss",
        &serde_json::json!({"outage":outage}).to_string(),
    );
    assert_eq!(st, 200);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        assert_eq!(host_view(&r.hub, &r.cookie, "linux")["warning"], false);
        std::thread::sleep(Duration::from_millis(100));
    }
    let host = host_view(&r.hub, &r.cookie, "linux");
    assert_eq!(host["state"], "unreachable");
    assert_eq!(host["warning"], false);
    assert_eq!(host["outage"].as_u64().unwrap(), outage);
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
    wait_host(&r.hub, &r.cookie, "same outage after hub restart", |h| {
        h["state"] == "unreachable"
    });
    let after = host_view(&r.hub, &r.cookie, "linux");
    assert_eq!(after["warning"], false);
    assert_eq!(after["outage"], outage);

    // Reconnecting ends the outage, restores controls, and the run is verified again.
    std::fs::remove_file(&r.down).unwrap();
    wait_host(&r.hub, &r.cookie, "the host to reconnect", |h| {
        h["state"] == "connected"
    });
    assert_eq!(host_view(&r.hub, &r.cookie, "linux")["warning"], false);
    assert_eq!(
        run_view(&r.hub, &r.cookie, &id)["verification"]["state"],
        "verified"
    );

    // A second outage is a new one and warns again.
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "the second outage", |h| {
        h["state"] == "unreachable"
    });
    let host = host_view(&r.hub, &r.cookie, "linux");
    assert_eq!(host["warning"], true);
    assert!(host["outage"].as_u64().unwrap() > outage);
}

#[test]
fn a_launch_whose_reply_is_lost_is_reconciled_without_a_second_launch() {
    // Creating the tab takes 3s on the spoke; the link is cut meanwhile.
    let r = remote(&[("FAKE_HERDR_TAB_DELAY", "3")]);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (_, v) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("the spoke to start creating the tab", || {
        count(&r.spoke_log, "tab create") == 1
    });
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);

    // The hub cannot know the outcome: unknown, not failed, and not retried.
    wait_until("the run to be marked unknown", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "unknown"
    });
    let run = run_view(&r.hub, &r.cookie, &id);
    assert!(run["detail"].as_str().unwrap().contains("unknown"), "{run}");
    // Claude Code is not running in the new tab yet, as far as Herdr says.
    write_pane_snapshot(
        &r.panes,
        r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9"}]}}"#,
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(3500)); // the spoke finishes and journals

    std::fs::remove_file(&r.down).unwrap();
    wait_until("the run to be reconciled with its pane", || {
        let run = run_view(&r.hub, &r.cookie, &id);
        run["pane_id"] == "w1:p9" && run["status"] == "unknown"
    });
    let run = run_view(&r.hub, &r.cookie, &id);
    assert!(
        run["detail"]
            .as_str()
            .unwrap()
            .contains("will not start it again"),
        "{run}"
    );

    // A manually started Claude in that terminal is not our unrecorded start.
    write_pane_snapshot(&r.panes, launched_snapshot()).unwrap();
    assert_call_counts_stay(&r.spoke_log, &[("tab create", 1), ("agent start", 0)]);
    assert_eq!(run_view(&r.hub, &r.cookie, &id)["status"], "unknown");
    // Throughout, exactly one tab was created and Claude was never started by a retry.
    assert_eq!(count(&r.spoke_log, "tab create"), 1);
    assert_eq!(count(&r.spoke_log, "agent start"), 0);
}

#[test]
fn a_launch_refused_before_sending_is_confirmed_as_not_launched() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "the host to go unreachable", |h| {
        h["state"] == "unreachable"
    });
    let (st, e) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    assert_ne!(st, 200);
    assert!(e["error"]
        .as_str()
        .unwrap()
        .contains("nothing was launched"));
    assert!(get(&r.hub, &r.cookie, "/api/run-summaries/v1")["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(count(&r.spoke_log, "tab create"), 0);
}

#[test]
fn a_different_spoke_at_the_same_target_is_refused_until_the_owner_rebinds() {
    let mut r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected"
    });
    let first = host_view(&r.hub, &r.cookie, "linux")["spoke_id"]
        .as_str()
        .unwrap()
        .to_string();

    let prior_ws = workstream(&r.hub, &r.cookie);
    let (_, prior) = remote_launch(&r.hub, &r.cookie, &prior_ws, "/tmp");
    let prior_id = prior["run"]["id"].as_str().unwrap().to_string();
    wait_until("prior run ready", || {
        run_view(&r.hub, &r.cookie, &prior_id)["status"] == "running"
    });

    // Replace the spoke with a fresh one (new state dir, so a new identity).
    r.spoke.child.kill().unwrap();
    r.spoke.child.wait().unwrap();
    let new_dir = r._dir.path().join("spoke2");
    std::fs::create_dir_all(&new_dir).unwrap();
    let second_authentication = synthetic_authentication();
    let mut second = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["spoke", "--state-dir"])
            .arg(&new_dir)
            .arg("--socket")
            .arg(&r.spoke.socket)
            .args(["--herdr-session", "demo", "--herdr-bin", FAKE_HERDR])
            .env("FAKE_HERDR_PANES", &r.panes)
            .env("FAKE_HERDR_LOG", &r.spoke_log)
            .env(
                "PATH",
                synthetic_authentication_path(second_authentication.path(), &[]),
            )
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "the identity mismatch", |h| {
        h["state"] == "identity_mismatch"
    });
    let host = host_view(&r.hub, &r.cookie, "linux");
    assert_eq!(host["warning"], true);
    assert!(
        host["detail"].as_str().unwrap().contains("Rebind"),
        "{host}"
    );
    assert_ne!(host["spoke_id"].as_str().unwrap(), first);
    // Control stays off.
    let ws = workstream(&r.hub, &r.cookie);
    let (st, _) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    assert_ne!(st, 200);

    // An explicit rebind trusts the new spoke.
    let (st, _) = post(
        &r.hub,
        &r.cookie,
        "/api/hosts/linux/rebind",
        &serde_json::json!({"spoke_id":host["spoke_id"]}).to_string(),
    );
    assert_eq!(st, 200);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected"
    });
    let bound = host_view(&r.hub, &r.cookie, "linux")["spoke_id"].clone();
    let old_view = run_view(&r.hub, &r.cookie, &prior_id);
    assert!(
        old_view["verification"]["reason"]
            .as_str()
            .unwrap()
            .contains("different or unverified spoke"),
        "{old_view}"
    );
    assert_ne!(bound, first.as_str());
    assert!(
        run_view(&r.hub, &r.cookie, &prior_id)["verification"]["controls"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        post(
            &r.hub,
            &r.cookie,
            &format!("/api/runs/{prior_id}/focus"),
            ""
        )
        .0,
        400
    );
    assert_eq!(host_view(&r.hub, &r.cookie, "linux")["affected_runs"], 0);

    // The binding is saved with the hub's state.
    let state = std::fs::read_to_string(r._dir.path().join("hub/state/state.json")).unwrap();
    let state = json(&state);
    let host = state["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == "linux")
        .unwrap();
    assert_eq!(
        host["spoke_id"], bound,
        "rebind did not persist the authoritative pin"
    );
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();
    r.hub = start_remote_hub(
        &r._dir.path().join("hub"),
        &r.spoke,
        &[("FAKE_SSH_PIDFILE", r.pids.to_str().unwrap())],
    );
    r.cookie = login(&r.hub);
    wait_host(&r.hub, &r.cookie, "rebound identity after restart", |h| {
        h["state"] == "connected" && h["spoke_id"] == bound
    });
    second.kill().ok();
    second.wait().ok();
}

#[test]
fn a_missing_spoke_is_reported_not_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let spoke = Spoke {
        _authentication: None,
        child: ChildGuard(Command::new("sleep").arg("60").spawn().unwrap()),
        socket: dir.path().join("none.sock"),
    };
    let h = start_remote_hub(&dir.path().join("hub"), &spoke, &[]);
    let cookie = login(&h);
    wait_host(&h, &cookie, "the host to be reported", |h| {
        h["state"] == "unreachable"
    });
    let host = host_view(&h, &cookie, "linux");
    assert!(host["detail"].as_str().unwrap().contains("spoke"), "{host}");
    assert_eq!(host["warning"], true);
}

fn test_link(
    spoke: &Spoke,
    pinned: &str,
    displayed: &str,
    session: &str,
    state: drover::host::HostState,
) -> std::sync::Arc<drover::host::Link> {
    use drover::host::*;
    let cfg = RemoteConfig {
        id: "linux".into(),
        target: "fakehost".into(),
        ssh_bin: FAKE_SSH.into(),
        remote_drover: env!("CARGO_BIN_EXE_drover").into(),
        spoke_socket: Some(spoke.socket.to_string_lossy().into_owned()),
    };
    let status = LinkStatus {
        herdr_target: None,
        state,
        detail: String::new(),
        spoke_id: Some(displayed.into()),
        herdr_session: Some(session.into()),
        last_seen_ms: None,
        down_since_ms: Some(1),
        outage: 1,
        dismissed_outage: None,
    };
    Link::new(
        cfg,
        Some(pinned.into()),
        Some(status),
        Box::new(|_| Ok(())),
        Box::new(|_| Ok(())),
    )
}

#[test]
fn reconnect_checks_actual_server_session_before_transmitting_a_control() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let env = [("FAKE_HERDR_LOG", log.to_str().unwrap())];
    let mut spoke = start_spoke(dir.path(), &env);
    let hello = spoke_rpc(&spoke, serde_json::json!({"op":"hello"}));
    let pin = hello["data"]["spoke_id"].as_str().unwrap().to_owned();
    let link = test_link(
        &spoke,
        &pin,
        &pin,
        "demo",
        drover::host::HostState::Connected,
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(rt.block_on(link.ping()));
    spoke.child.kill().unwrap();
    spoke.child.wait().unwrap();
    let _replacement = start_spoke_session(dir.path(), &env, "replacement-session");
    let result = rt.block_on(drover::host::Herdr::Remote(link).focus_pane(
        "w1:p9",
        drover::host::RequestIdentity {
            target: None,
            id: "focus",
            spoke: Some(&pin),
            session: "demo",
        },
    ));
    assert!(result.is_err());
    assert_eq!(count(&log, "agent focus"), 0);
}

#[test]
fn rebind_does_not_trust_a_different_next_responder() {
    let dir = tempfile::tempdir().unwrap();
    let spoke = start_spoke(dir.path(), &[]);
    let link = test_link(
        &spoke,
        "original-spoke",
        "displayed-spoke",
        "demo",
        drover::host::HostState::IdentityMismatch,
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(rt.block_on(link.rebind("displayed-spoke")).is_err());
    assert_eq!(link.pinned().as_deref(), Some("original-spoke"));
}

#[test]
fn deletion_retires_remote_capabilities_after_durable_commit_and_reconciles_lost_ack() {
    let fault = tempfile::tempdir().unwrap();
    let drop_reply = fault.path().join("drop-retirement");
    std::fs::write(&drop_reply, "drop").unwrap();
    let r = remote_with_hub_env(
        &[],
        &[("FAKE_SSH_RETIRE_DROP", drop_reply.to_str().unwrap())],
    );
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    let ws = workstream(&r.hub, &r.cookie);
    let (_, v) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("remote ready", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "running"
    });
    let config = r._dir.path().join("spoke/mcp").join(format!("{id}.json"));
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    std::fs::write(&r.panes, r#"{"result":{"panes":[]}}"#).unwrap();
    // Archive lists what it leaves behind; the same action repeats with those keys.
    let (status, listed) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/runs/{id}/archive"),
        r#"{}"#,
    );
    assert_eq!(status, 400, "{listed}");
    let keys: Vec<_> = listed["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["key"].clone())
        .collect();
    let (status, body) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/runs/{id}/archive"),
        &serde_json::json!({ "acknowledged": keys }).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let target = serde_json::json!({"kind":"run","id":id});
    let (status, body) = post(
        &r.hub,
        &r.cookie,
        "/api/deletions/preview",
        &serde_json::json!({"target":target}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let preview = body["deletion_preview"].clone();
    let hub_state = r._dir.path().join("hub/state/state.json");
    let before = json(&std::fs::read_to_string(&hub_state).unwrap());
    // A failed hub save must preserve both the run and its remote capability.
    let fail = hub_state.with_extension("json.tmp");
    std::fs::create_dir(&fail).unwrap();
    let (status, _) = post(
        &r.hub,
        &r.cookie,
        "/api/deletions",
        &serde_json::json!({"expected":preview,"confirmation":preview["confirmation"]}).to_string(),
    );
    assert_ne!(status, 200);
    std::fs::remove_dir(&fail).unwrap();
    let unchanged = json(&std::fs::read_to_string(&hub_state).unwrap());
    assert_eq!(unchanged["runs"], before["runs"]);
    let (error, message) = mcp.tool(
        "drover_report_status",
        serde_json::json!({"message":"still registered"}),
    );
    assert!(!error, "{message}");
    wait_until("accepted report imported before preview", || {
        run_view(&r.hub, &r.cookie, &id)["reported_status"] == "still registered"
    });
    // Re-preview because the accepted status report can change the frozen run.
    let (status, body) = post(
        &r.hub,
        &r.cookie,
        "/api/deletions/preview",
        &serde_json::json!({"target":target}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let preview = body["deletion_preview"].clone();
    let (status, body) = post(
        &r.hub,
        &r.cookie,
        "/api/deletions",
        &serde_json::json!({"expected":preview,"confirmation":preview["confirmation"]}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    wait_until("durable remote retirement with lost reply", || {
        drop_reply.with_extension("observed").exists()
            || std::path::PathBuf::from(format!("{}.observed", drop_reply.display())).exists()
    });
    let state = json(&std::fs::read_to_string(&hub_state).unwrap());
    assert!(state["retired_runs"][&id]["remote_pending"]
        .as_bool()
        .unwrap());
    assert!(state["runs"].as_array().unwrap().is_empty());
    let (error, message) = mcp.tool(
        "drover_report_status",
        serde_json::json!({"message":"deleted private payload"}),
    );
    assert!(error, "{message}");
    assert!(message.contains("capability"), "{message}");
    std::fs::remove_file(&r.down).unwrap();
    wait_until("retirement acknowledgment reconciled", || {
        json(&std::fs::read_to_string(&hub_state).unwrap())["retired_runs"][&id]["remote_pending"]
            == false
    });
    let state = json(&std::fs::read_to_string(&hub_state).unwrap());
    assert!(state["runs"].as_array().unwrap().is_empty());
    assert!(!state.to_string().contains("deleted private payload"));
    let remote_state =
        json(&std::fs::read_to_string(r._dir.path().join("spoke/agent-state.json")).unwrap());
    assert!(remote_state["channels"].get(&id).is_none());
    assert!(remote_state["outbox"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["run_id"] != id));
}

#[test]
fn remote_mcp_reports_and_questions_queue_offline_replay_once_and_deliver_answers() {
    assert_remote_mcp_offline_replay("claude");
}

#[test]
fn remote_codex_mcp_queues_and_replays_offline() {
    assert_remote_mcp_offline_replay("codex");
}

#[test]
fn remote_opencode_mcp_queues_and_replays_offline() {
    assert_remote_mcp_offline_replay("opencode");
}

fn assert_remote_mcp_offline_replay(cli: &str) {
    let mut r = remote(&[]);
    let mut snapshot = json(launched_snapshot());
    snapshot["result"]["panes"][0]["agent"] = serde_json::json!(cli);
    snapshot["result"]["panes"][0]["agent_session"] = serde_json::json!("remote-conversation");
    write_pane_snapshot(&r.panes, snapshot.to_string()).unwrap();
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    let ws = workstream(&r.hub, &r.cookie);
    let (status, v) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":"/tmp", "host":"linux", "cli":cli}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("remote ready", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "running"
    });
    let config_dir = r._dir.path().join("spoke/mcp");
    let bridge = || {
        if cli == "claude" {
            let config = config_dir.join(format!("{id}.json"));
            McpClient::from_config(config.to_str().unwrap())
        } else {
            use std::os::unix::fs::PermissionsExt;
            let script = config_dir.join(format!("{id}.sh"));
            assert_eq!(
                script.metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
            let log = std::fs::read_to_string(&r.spoke_log).unwrap();
            assert!(log.contains(script.to_str().unwrap()), "{log}");
            assert!(
                !log.contains("--spoke-token"),
                "capability exposed to Herdr"
            );
            McpClient::from_command("/bin/sh", &[script.to_str().unwrap().into()])
        }
    };
    let mut mcp = bridge();
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "offline", |h| {
        h["state"] == "unreachable"
    });
    let (error, message) = mcp.tool(
        "drover_report_status",
        serde_json::json!({"message":"offline status","doing":"syncing","next":"none","blocked":"no network"}),
    );
    assert!(!error, "{message}");
    assert!(message.contains("execution host"));
    let (error, message) = mcp.tool(
        "drover_ask_question",
        serde_json::json!({"question":"Offline choice?","choices":["blue","red"],"wait_seconds":0}),
    );
    assert!(!error, "{message}");
    assert!(message.contains("queued locally"));
    assert!(questions(&r.hub, &r.cookie).as_array().unwrap().is_empty());
    let data =
        json(&std::fs::read_to_string(r._dir.path().join("spoke/agent-state.json")).unwrap());
    let qid = data["questions"][0]["id"].as_str().unwrap().to_string();
    let event_ids: Vec<_> = data["outbox"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].clone())
        .collect();
    drop(mcp);
    let screen = r._dir.path().join("screen");
    let rule = "─".repeat(20);
    let box_holding = |input: &str| {
        std::fs::write(&screen, format!("{rule}\n❯\u{a0}{input}\n{rule}\n")).unwrap();
    };
    box_holding("draft words");
    r.spoke.child.kill().unwrap();
    r.spoke.child.wait().unwrap();
    r.spoke = start_spoke(
        &r._dir.path().join("spoke"),
        &[
            ("FAKE_HERDR_PANES", r.panes.to_str().unwrap()),
            ("FAKE_HERDR_LOG", r.spoke_log.to_str().unwrap()),
            ("FAKE_HERDR_SCREEN", screen.to_str().unwrap()),
        ],
    );
    let recovered =
        json(&std::fs::read_to_string(r._dir.path().join("spoke/agent-state.json")).unwrap());
    assert_eq!(recovered["questions"][0]["id"], qid);
    assert_eq!(
        recovered["outbox"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].clone())
            .collect::<Vec<_>>(),
        event_ids
    );
    std::fs::remove_file(&r.down).unwrap();
    wait_until("question replay", || {
        questions(&r.hub, &r.cookie)
            .as_array()
            .unwrap()
            .iter()
            .any(|q| q["id"] == qid)
    });
    wait_until("status replay", || {
        run_view(&r.hub, &r.cookie, &id)["reported_status"] == "offline status"
    });
    let parts = run_view(&r.hub, &r.cookie, &id)["status_parts"].clone();
    assert_eq!(parts["doing"], "syncing");
    assert_eq!(parts["blocked"], "no network");
    assert!(parts["next"].is_null());
    std::thread::sleep(Duration::from_millis(2200));
    assert_eq!(
        questions(&r.hub, &r.cookie)
            .as_array()
            .unwrap()
            .iter()
            .filter(|q| q["id"] == qid)
            .count(),
        1
    );
    assert_eq!(
        post(
            &r.hub,
            &r.cookie,
            &format!("/api/questions/{qid}/answer"),
            r#"{"answer":"teal, not either"}"#
        )
        .0,
        200
    );
    // Only Claude Code's box is checked.
    if cli == "claude" {
        wait_until("the draft hold to show", || {
            questions(&r.hub, &r.cookie)[0]["wake_wait"]
                .as_str()
                .is_some_and(|reason| reason.contains("already holds text"))
        });
        assert_eq!(count(&r.spoke_log, "agent prompt"), 0);
        box_holding("");
    }
    wait_until("verified remote wake", || {
        count(&r.spoke_log, "agent prompt") == 1
    });
    let mut mcp = bridge();
    let (error, answer) = mcp.tool("drover_get_answer", serde_json::json!({"question_id":qid}));
    assert!(!error && answer.contains("teal, not either"), "{answer}");
    wait_until("delivery replay", || {
        questions(&r.hub, &r.cookie)[0]["status"] == "delivered"
    });
    assert_eq!(count(&r.spoke_log, "agent prompt"), 1);
}

#[test]
fn a_spoke_run_claims_work_through_the_hub_and_offline_is_unknown_not_nobody() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    let ws = workstream(&r.hub, &r.cookie);
    let (_, v) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("remote ready", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "running"
    });
    let config = r._dir.path().join("spoke/mcp").join(format!("{id}.json"));
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    let claim = serde_json::json!({"repository":"o/r","branch":"fix","intent":"claim"});
    // The spoke learns that the hub relays work from its first sync.
    let mut answer = String::new();
    wait_until("relayed claim", || {
        let (error, text) = mcp.tool("drover_work", claim.clone());
        assert!(!error, "{text}");
        answer = text;
        !answer.contains("unknown\"")
    });
    assert!(json(&answer)["claimed_by_you"] == true, "{answer}");

    let (error, refused) = mcp.tool("drover_work", serde_json::json!({"repository":"o/r"}));
    assert!(
        error && refused.contains("branch or a pull_request"),
        "{refused}"
    );

    // The hub's refusal comes back to the sender.
    let (error, refused) = mcp.tool(
        "drover_send_message",
        serde_json::json!({"run_id":"run_missing","text":"hi","request_id":"m1"}),
    );
    assert!(error && refused.contains("unknown recipient"), "{refused}");

    let (error, refused) = mcp.tool(
        "drover_wait",
        serde_json::json!({"kind":"run_finished","run_id":"run_missing"}),
    );
    assert!(error, "{refused}");

    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "offline", |h| {
        h["state"] == "unreachable"
    });
    let (error, offline) = mcp.tool(
        "drover_work",
        serde_json::json!({"repository":"o/r","branch":"other","intent":"claim"}),
    );
    assert!(!error, "{offline}");
    assert!(json(&offline)["unrecorded"].is_string(), "{offline}");
    let state = std::fs::read_to_string(r._dir.path().join("spoke/agent-state.json")).unwrap();
    assert!(
        !state.contains("\"other\""),
        "the request is withdrawn: {state}"
    );
    assert!(json(&offline)["unknown"].is_string(), "{offline}");
    assert!(json(&offline)["others"].is_null(), "{offline}");
}

#[test]
fn a_spoke_run_withdraws_its_question_through_the_hub() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    let ws = workstream(&r.hub, &r.cookie);
    let (_, v) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("remote ready", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "running"
    });
    let config = r._dir.path().join("spoke/mcp").join(format!("{id}.json"));
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    let (error, text) = mcp.tool(
        "drover_ask_question",
        serde_json::json!({"question":"Still needed?","wait_seconds":0}),
    );
    assert!(!error, "{text}");
    wait_until("question on the hub", || {
        !questions(&r.hub, &r.cookie).as_array().unwrap().is_empty()
    });
    let qid = questions(&r.hub, &r.cookie)[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let withdraw = serde_json::json!({"question_id":qid});
    let mut answer = String::new();
    // The spoke learns that the hub takes withdrawals from its first sync.
    wait_until("relayed withdrawal", || {
        let (error, text) = mcp.tool("drover_withdraw_question", withdraw.clone());
        answer = text;
        !error
    });
    assert!(answer.starts_with("1 question(s)"), "{answer}");
    assert_eq!(questions(&r.hub, &r.cookie)[0]["status"], "withdrawn");
    let (status, body) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/questions/{qid}/answer"),
        r#"{"answer":"yes"}"#,
    );
    assert_eq!(status, 400);
    assert!(body.to_string().contains("withdrew"), "{body}");
    let (_, text) = mcp.tool("drover_get_answer", serde_json::json!({"question_id":qid}));
    assert!(text.contains("You withdrew"), "{text}");
    assert_eq!(count(&r.spoke_log, "agent prompt"), 0);
}

#[test]
fn remote_sync_progresses_after_large_answer_history_and_event_backlog() {
    let mut r = remote(&[]);
    let mut snapshot = json(launched_snapshot());
    snapshot["result"]["panes"][0]["agent_session"] = serde_json::json!("remote-conversation");
    write_pane_snapshot(&r.panes, snapshot.to_string()).unwrap();
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    let ws = workstream(&r.hub, &r.cookie);
    let (_, launched) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = launched["run"]["id"].as_str().unwrap().to_string();
    wait_until("ready", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "running"
    });
    let ready_run = run_view(&r.hub, &r.cookie, &id);
    let base = r._dir.path().to_path_buf();
    let config = base.join("spoke/mcp").join(format!("{id}.json"));
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    let (error, message) = mcp.tool(
        "drover_ask_question",
        serde_json::json!({"question":"Seed synthetic history?","wait_seconds":0}),
    );
    assert!(!error, "{message}");
    wait_until("seed import", || {
        !questions(&r.hub, &r.cookie).as_array().unwrap().is_empty()
    });
    drop(mcp);
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();
    r.spoke.child.kill().unwrap();
    r.spoke.child.wait().unwrap();
    cut_relays(&r.pids);
    // Seed durable synthetic history while both processes are stopped. More
    // than one MiB of saved answers and unacknowledged events must cross the
    // same real hub/spoke protocol without exceeding any individual frame.
    let remote_path = base.join("spoke/agent-state.json");
    let hub_path = base.join("hub/state/state.json");
    let mut remote = json(&std::fs::read_to_string(&remote_path).unwrap());
    let mut hub = json(&std::fs::read_to_string(&hub_path).unwrap());
    let template = remote["questions"][0].clone();
    let history: Vec<_> = (0..300)
        .map(|n| {
            let mut q = template.clone();
            q["id"] = serde_json::json!(format!("history_{n}"));
            q["answer"] = serde_json::json!("a".repeat(4000));
            q["status"] = serde_json::json!("delivered");
            q["wake_outcome"] = serde_json::json!("submitted");
            q
        })
        .collect();
    assert!(serde_json::to_vec(&history).unwrap().len() > 1 << 20);
    remote["questions"] = serde_json::json!(history);
    hub["questions"] = remote["questions"].clone();
    hub["remote_answer_receipts"] = serde_json::json!([]);
    hub["remote_sync_cursors"] = serde_json::json!({});
    let mut events = vec![
        serde_json::json!({"id":"retained-unknown","sequence":1,"run_id":"unknown-run","emitted_ms":1,"payload":{"kind":"status","message":"retain me"},"instance":null}),
    ];
    for n in 0..300 {
        events.push(serde_json::json!({"id":format!("backlog_{n}"),"sequence":n+2,"run_id":id,"emitted_ms":n+2,"payload":{"kind":"status","message":format!("backlog {n} {}", "x".repeat(3900))},"instance":{"pane_id":"w1:p9","terminal_id":ready_run["terminal_id"],"agent_session":"remote-conversation"}}));
    }
    assert!(serde_json::to_vec(&events).unwrap().len() > 1 << 20);
    remote["outbox"] = serde_json::json!(events);
    remote["next_sequence"] = serde_json::json!(301);
    std::fs::write(&remote_path, remote.to_string()).unwrap();
    std::fs::write(&hub_path, hub.to_string()).unwrap();
    r.spoke = start_spoke(
        &base.join("spoke"),
        &[
            ("FAKE_HERDR_PANES", r.panes.to_str().unwrap()),
            ("FAKE_HERDR_LOG", r.spoke_log.to_str().unwrap()),
        ],
    );
    let start_hub = |spoke: &Spoke| {
        start_remote_hub(
            &base.join("hub"),
            spoke,
            &[
                ("FAKE_SSH_DOWN", r.down.to_str().unwrap()),
                ("FAKE_SSH_PIDFILE", r.pids.to_str().unwrap()),
            ],
        )
    };
    r.hub = start_hub(&r.spoke);
    r.cookie = login(&r.hub);
    // 300 saved answers and 300 events cross the real protocol: the budget is for a loaded machine, not a bound on the replay.
    poll_until_every(
        "the history and event backlog replay",
        Duration::from_secs(240),
        Duration::from_millis(100),
        || {
            let state = json(&std::fs::read_to_string(&hub_path).unwrap());
            let receipts = state["remote_answer_receipts"].as_array().unwrap().len();
            if receipts != 300 {
                return Err((receipts, String::new()));
            }
            let reported = run_view(&r.hub, &r.cookie, &id)["reported_status"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(12)
                .collect::<String>();
            if reported.starts_with("backlog 299 ") {
                Ok(())
            } else {
                Err((receipts, reported))
            }
        },
    );
    assert_eq!(questions(&r.hub, &r.cookie).as_array().unwrap().len(), 300);
    let pending = json(&std::fs::read_to_string(&remote_path).unwrap());
    assert!(pending["outbox"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["id"] == "retained-unknown"));
    // Receipt retirement survives a hub restart, and a later question still
    // imports, receives its new owner answer, and acknowledges delivery.
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();
    r.hub = start_hub(&r.spoke);
    r.cookie = login(&r.hub);
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    let (error, message) = mcp.tool("drover_ask_question", serde_json::json!({"question":"After cumulative history?","choices":["blue"],"wait_seconds":0}));
    assert!(!error, "{message}");
    wait_until("new question after history", || {
        questions(&r.hub, &r.cookie).as_array().unwrap().len() == 301
    });
    let qs = questions(&r.hub, &r.cookie);
    let q = qs
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["text"] == "After cumulative history?")
        .unwrap();
    let qid = q["id"].as_str().unwrap();
    assert_eq!(
        post(
            &r.hub,
            &r.cookie,
            &format!("/api/questions/{qid}/answer"),
            r#"{"answer":"blue"}"#
        )
        .0,
        200
    );
    wait_until("new receipt after history", || {
        json(&std::fs::read_to_string(&hub_path).unwrap())["remote_answer_receipts"]
            .as_array()
            .unwrap()
            .len()
            == 301
    });
    let (error, result) = mcp.tool("drover_get_answer", serde_json::json!({"question_id":qid}));
    assert!(!error && result.contains("blue"), "{result}");
}

#[test]
fn remote_workflow_preview_and_confirmation_use_the_selected_execution_host() {
    assert_remote_workflow_launch("claude");
}

#[test]
fn remote_codex_workflow_uses_the_selected_execution_host() {
    assert_remote_workflow_launch("codex");
}

#[test]
fn remote_opencode_workflow_uses_the_selected_execution_host() {
    assert_remote_workflow_launch("opencode");
}

fn assert_remote_workflow_launch(cli: &str) {
    let model = match cli {
        "codex" => "gpt-fixture",
        "opencode" => "test/model",
        _ => "sonnet",
    };
    let r = remote(&[("FAKE_HERDR_CLI", cli)]);
    let mut snapshot = json(launched_snapshot());
    snapshot["result"]["panes"][0]["agent"] = serde_json::json!(cli);
    write_pane_snapshot(&r.panes, snapshot.to_string()).unwrap();
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    let ws = workstream(&r.hub, &r.cookie);
    let overview = get(&r.hub, &r.cookie, "/api/overview");
    let pid = overview["projects"][0]["id"].as_str().unwrap();
    let checkout = r._dir.path().join("checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    assert_eq!(
        post(
            &r.hub,
            &r.cookie,
            &format!("/api/projects/{pid}/execution"),
            &serde_json::json!({"default_host":"linux","checkouts":{"linux":checkout}}).to_string()
        )
        .0,
        200
    );
    let (_, workflow) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/projects/{pid}/workflows"),
        &serde_json::json!({
            "name": "Remote review",
            "instructions": "Read the remote checkout",
            "cli": cli,
            "host": "linux",
            "model": model,
        })
        .to_string(),
    );
    let options =
        serde_json::json!({"workflow_id":workflow["workflow"]["id"],"prompt":"Report findings"});
    let (status, preview) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/workstreams/{ws}/preview"),
        &options.to_string(),
    );
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["preview"]["host"], "linux");
    assert_eq!(preview["preview"]["cli"], cli);
    let body=serde_json::json!({"request_id":"remote-confirmation","options":options,"expected":preview["preview"]}).to_string();
    let (status, run) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/workstreams/{ws}/workflow-runs"),
        &body,
    );
    assert_eq!(status, 200, "{run}");
    let id = run["run"]["id"].as_str().unwrap();
    assert_eq!(run["run"]["host"], "linux");
    wait_until("remote workflow prompt", || {
        run_view(&r.hub, &r.cookie, id)["launch_prompt_outcome"] == "submitted"
    });
    let (_, again) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/workstreams/{ws}/workflow-runs"),
        &body,
    );
    assert_eq!(again["run"]["id"], id);
    assert_eq!(count(&r.spoke_log, "agent prompt"), 1);
    let launch_log = std::fs::read_to_string(&r.spoke_log).unwrap();
    if cli == "opencode" {
        assert!(
            launch_log.contains(r#""model":"test/model""#),
            "{launch_log}"
        );
        assert!(!launch_log.contains("--model"));
    } else {
        assert!(
            launch_log.contains(&format!("--model {model}")),
            "{launch_log}"
        );
    }
    assert_eq!(
        count(&r._dir.path().join("hub-herdr.log"), "agent prompt"),
        0
    );
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "offline", |h| {
        h["state"] == "unreachable"
    });
    assert_eq!(
        post(
            &r.hub,
            &r.cookie,
            &format!("/api/workstreams/{ws}/preview"),
            &options.to_string()
        )
        .0,
        400
    );
}

#[test]
fn spoke_without_session_flag_uses_normal_endpoint_and_preserves_session_identity() {
    let dir = tempfile::tempdir().unwrap();
    let spoke_dir = dir.path().join("spoke");
    let hub_dir = dir.path().join("hub");
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"normal-remote","agent_status":"idle"}]}).to_string()).unwrap();
    let env = [
        ("FAKE_HERDR_ALLOW_SESSION", "default"),
        ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
    ];
    let spoke = start_spoke_selection(&spoke_dir, &env, None);
    let hub = start_remote_hub(&hub_dir, &spoke, &env);
    let cookie = login(&hub);
    wait_host(&hub, &cookie, "normal spoke", |v| v["state"] == "connected");
    assert_eq!(
        host_view(&hub, &cookie, "linux")["herdr_session"],
        "default"
    );
    let ws = workstream(&hub, &cookie);
    let (st, launched) = remote_launch(&hub, &cookie, &ws, "/tmp");
    assert_eq!(st, 200, "{launched}");
    let id = launched["run"]["id"].as_str().unwrap();
    wait_until("normal remote run", || {
        run_view(&hub, &cookie, id)["status"] == "running"
    });
    assert_eq!(run_view(&hub, &cookie, id)["herdr_session"], "default");
    drop(hub);
    drop(spoke);

    // Same durable spoke, different selected Herdr server with matching live IDs.
    let spoke = start_spoke_session(&spoke_dir, &env, "demo");
    let hub = start_remote_hub(&hub_dir, &spoke, &env);
    let cookie = login(&hub);
    wait_host(&hub, &cookie, "changed named session", |v| {
        v["state"] == "connected" && v["herdr_session"] == "demo"
    });
    assert_eq!(
        run_view(&hub, &cookie, id)["verification"]["state"],
        "unverified"
    );
    assert_eq!(
        post(&hub, &cookie, &format!("/api/runs/{id}/focus"), "").0,
        400
    );
}

#[test]
fn a_lost_reply_after_a_pane_busy_refusal_reconciles_to_failed() {
    // F2b #4: the live path records agent_pane_busy as "Agent was not started".
    let r = remote(&[
        ("FAKE_HERDR_PANE_BUSY", "1"),
        ("FAKE_HERDR_START_DELAY", "3"),
    ]);
    wait_host(&r.hub, &r.cookie, "remote connected", |v| {
        v["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (st, v) = remote_launch(&r.hub, &r.cookie, &ws, r._dir.path().to_str().unwrap());
    assert_eq!(st, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("start attempted on spoke", || {
        count(&r.spoke_log, "agent start") == 1
    });
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_until("lost start unknown", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "unknown"
    });
    let journal_path = r._dir.path().join("spoke/journal.json");
    wait_until("durable busy refusal", || {
        std::fs::read(&journal_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .is_some_and(|j| j[format!("{id}:start")]["reply"]["ok"] == false)
    });
    std::fs::remove_file(&r.down).unwrap();
    wait_until("refusal reconciles to failed", || {
        let v = run_view(&r.hub, &r.cookie, &id);
        v["status"] == "failed"
            && v["detail"]
                .as_str()
                .is_some_and(|d| d.contains("Agent was not started"))
    });
    assert_eq!(count(&r.spoke_log, "agent start"), 1);
}

fn spoke_sync_fixture(check_agent_state: bool) {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let log = dir.path().join("directory-syncs");
    let spoke = start_spoke(
        &dir.path().join("spoke"),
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
    let call = |request: serde_json::Value| {
        let mut socket = UnixStream::connect(&spoke.socket).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        writeln!(socket, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).unwrap();
        json(&line)
    };
    let request = if check_agent_state {
        let id = call(serde_json::json!({"op":"hello"}))["data"]["spoke_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut store = drover::state::Store::open(dir.path().join("hub.json")).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let mut run = store.create_run(&ws.id, "claude", "/tmp", "demo").unwrap();
        run.spoke_id = Some(id);
        serde_json::json!({"op":"prepare_run", "run":run})
    } else {
        serde_json::json!({"op":"create_tab", "request_id":"sync-check", "workspace":"demo", "cwd":"/tmp", "label":"sync-check"})
    };
    let before = count(&log, "directory sync");
    let reply = call(request);
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(
        count(&log, "directory sync") > before,
        "acknowledged spoke save did not sync the parent directory"
    );
}

#[test]
fn spoke_journal_syncs_its_parent_before_acknowledging() {
    spoke_sync_fixture(false);
}

#[test]
fn spoke_agent_state_syncs_its_parent_before_acknowledging() {
    spoke_sync_fixture(true);
}

/// `drover relay` with stdin held open, and the spoke's end of its connection.
fn connected_relay(stdout: Stdio, stderr: Stdio) -> (ChildGuard, std::os::unix::net::UnixStream) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("relay.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut relay = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["relay", "--socket"])
            .arg(&socket)
            .stdin(Stdio::piped())
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .unwrap(),
    );
    let peer = poll_until_every(
        "the relay to connect",
        Duration::from_secs(30),
        Duration::from_millis(10),
        || match listener.accept() {
            Ok((peer, _)) => Ok(peer),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    relay.try_wait().unwrap().is_none(),
                    "relay exited before connecting"
                );
                Err("not connected")
            }
            Err(error) => panic!("relay accept failed: {error}"),
        },
    );
    // BSDs hand down the listener's non-blocking flag to the accepted socket.
    peer.set_nonblocking(false).unwrap();
    (relay, peer)
}

fn relay_status(relay: &mut ChildGuard) -> std::process::ExitStatus {
    poll_until_every(
        "the relay to exit",
        Duration::from_secs(30),
        Duration::from_millis(10),
        || relay.try_wait().unwrap().ok_or("still running"),
    )
}

#[test]
fn relay_exits_when_spoke_closes_with_stdin_still_open() {
    let (mut relay, peer) = connected_relay(Stdio::null(), Stdio::piped());
    // Let tokio start its blocking stdin read, then close only the spoke end.
    std::thread::sleep(Duration::from_millis(200));
    drop(peer);
    assert!(relay_status(&mut relay).success());
}

#[test]
fn relay_exits_on_a_socket_error_when_stderr_has_no_reader() {
    let (mut relay, mut peer) = connected_relay(Stdio::piped(), Stdio::piped());
    // With stdout unread too, forwarding this line is the error the relay
    // reports. Stdin stays open, so its blocking read is still outstanding.
    drop(relay.stdout.take());
    drop(relay.stderr.take());
    peer.write_all(b"{}\n").unwrap();
    assert_eq!(relay_status(&mut relay).code(), Some(1));
}

#[test]
fn a_stalled_spoke_directory_probe_does_not_block_hello() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mount");
    std::fs::create_dir(&path).unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let spoke = start_spoke(
        &dir.path().join("spoke"),
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_FS_STALL_PATH", path.to_str().unwrap()),
            ("TOKIO_WORKER_THREADS", "1"),
        ],
    );
    let mut probe = std::os::unix::net::UnixStream::connect(&spoke.socket).unwrap();
    writeln!(
        probe,
        "{}",
        serde_json::json!({"op":"check_directory","path":path})
    )
    .unwrap();
    wait_until("directory probe entered", || {
        path.with_extension("entered").exists()
    });
    let mut hello = std::os::unix::net::UnixStream::connect(&spoke.socket).unwrap();
    writeln!(hello, "{{\"op\":\"hello\"}}").unwrap();
    let result = read_line_with_timeout(
        &mut std::io::BufReader::new(hello),
        Duration::from_millis(500),
    );
    std::fs::write(path.with_extension("release"), "go").unwrap();
    assert!(json(&result.expect("filesystem probe blocked Hello"))["ok"]
        .as_bool()
        .unwrap());
}

pub(crate) fn spoke_rpc(spoke: &Spoke, request: serde_json::Value) -> serde_json::Value {
    let mut socket = std::os::unix::net::UnixStream::connect(&spoke.socket).unwrap();
    writeln!(socket, "{request}").unwrap();
    let line = read_line_with_timeout(
        &mut std::io::BufReader::new(socket),
        Duration::from_secs(10),
    )
    .unwrap();
    json(&line)
}

#[test]
fn a_real_directory_sync_failure_refuses_the_spoke_request_and_a_retry_gets_the_same_answer() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let armed = dir.path().join("armed");
    let spoke = start_spoke(
        &dir.path().join("spoke"),
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_FAIL_DIR_SYNC", armed.to_str().unwrap()),
        ],
    );
    std::fs::write(&armed, "fail").unwrap();
    let request = serde_json::json!({"op":"create_tab","request_id":"committed","workspace":"demo","cwd":"/tmp","label":"committed"});
    let refused = spoke_rpc(&spoke, request.clone());
    std::fs::remove_file(&armed).unwrap();
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("the request was not run"),
        "{refused}"
    );
    // The operation did not run, so the entry is settled in memory as that
    // reply: every retry gets the same answer and is never run.
    for _ in 0..2 {
        let reply = spoke_rpc(&spoke, request.clone());
        assert_eq!(reply, refused, "{reply}");
    }
    // Disk still holds the in-flight entry until the next save, so a restart
    // before then would answer ambiguous.
    let disk = json(&std::fs::read_to_string(dir.path().join("spoke/journal.json")).unwrap());
    assert!(disk["committed"]["reply"].is_null(), "{disk}");
}

#[test]
fn spoke_refuses_to_advertise_identity_without_file_sync() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("spoke");
    let shim = filesystem_fault_shim(dir.path());
    let mut child = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["spoke", "--state-dir"])
            .arg(&state)
            .args(["--herdr-bin", FAKE_HERDR, "--herdr-session", "demo"])
            .env(
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim,
            )
            .env("TEST_FAIL_FILE_SYNC_PATH", state.join("spoke-id.tmp"))
            .env("TEST_HOLD_FILE_SYNC_FAILURE", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    wait_until("spoke identity file sync reached", || {
        state.join("spoke-id.tmp.entered").exists()
    });
    let socket = std::os::unix::net::UnixStream::connect(state.join("spoke.sock"));
    std::fs::write(state.join("spoke-id.tmp.release"), "").unwrap();
    let mut socket = socket.unwrap();
    let hello = writeln!(socket, "{{\"op\":\"hello\"}}").and_then(|_| {
        read_line_with_timeout(&mut std::io::BufReader::new(socket), Duration::from_secs(2))
    });
    match hello {
        Ok(line) => assert!(!json(&line)["data"]["spoke_id"].is_string(), "{line}"),
        Err(error) => assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::BrokenPipe
            ),
            "{error}"
        ),
    }
    // The listener is bound before Spoke::open; its pathname alone does not
    // advertise an identity. Startup must fail before serving Hello.
    let status = poll_until_every(
        "the spoke to fail the identity save",
        Duration::from_secs(30),
        Duration::from_millis(10),
        || child.try_wait().unwrap().ok_or("still running"),
    );
    assert!(!status.success());
    assert!(!state.join("spoke-id").exists());
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        stderr.contains("syncing spoke identity") && stderr.contains("spoke-id.tmp"),
        "{stderr}"
    );
}

/// Owner prompts to a remote run, over the existing PROTOCOL 5 `prompt_run`.
/// The queue is seeded into the hub's state file, which the hub resumes, so
/// these tests exercise delivery rather than the enqueue route. All of it is
/// synthetic: a real spoke process, a fake SSH relay and a fake Herdr.
mod remote_owner_prompts {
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

    struct Rig {
        r: Remote,
        run: String,
        capture: std::path::PathBuf,
        hold: std::path::PathBuf,
    }
    impl Rig {
        fn hub_dir(&self) -> std::path::PathBuf {
            self.r._dir.path().join("hub")
        }
        fn hub_env(&self) -> Vec<(&str, String)> {
            vec![
                ("FAKE_SSH_DOWN", self.r.down.to_str().unwrap().into()),
                ("FAKE_SSH_PIDFILE", self.r.pids.to_str().unwrap().into()),
                ("FAKE_SSH_PROMPT_HOLD", self.hold.to_str().unwrap().into()),
            ]
        }
        fn snapshot(terminal: &str, pane: &str, status: &str) -> serde_json::Value {
            serde_json::json!({"result":{"panes":[{"pane_id":pane,"terminal_id":terminal,"workspace_id":"w1","tab_id":"w1:t9","agent_status":status,"agent":"claude","agent_session":"sess-r","cwd":"/work"}]}})
        }
        fn panes(&self, terminal: &str, pane: &str, status: &str) {
            write_pane_snapshot(
                &self.r.panes,
                Self::snapshot(terminal, pane, status).to_string(),
            )
            .unwrap();
        }
        /// The idle recorded pane with Herdr's turn counters.
        fn idle_after_turns(&self, state_change_seq: u64, completion_seq: u64) {
            let mut snapshot = Self::snapshot("term_new", "w1:p9", "idle");
            snapshot["result"]["agents"] = serde_json::json!([{"pane_id":"w1:p9","state_change_seq":state_change_seq,"completion_seq":completion_seq}]);
            write_pane_snapshot(&self.r.panes, snapshot.to_string()).unwrap();
        }
        /// Restart the hub with `prompts` (request ID, text) queued for the run.
        fn restart_with_queue(&mut self, prompts: &[(&str, &str)]) {
            self.r.hub.child.kill().unwrap();
            self.r.hub.child.wait().unwrap();
            let path = state_file(&self.hub_dir());
            let mut state = json(&std::fs::read_to_string(&path).unwrap());
            let now = 1_000u64;
            state["deliveries"] = prompts
                .iter()
                .map(|(id, text)| {
                    serde_json::json!({
                        "request_id": id, "run_id": self.run, "origin": "owner",
                        "state": "queued", "content": text, "content_hash": "seed",
                        "salt": "seed", "created_ms": now, "updated_ms": now,
                        "detail": "Queued until the run is verified idle"
                    })
                })
                .collect();
            std::fs::write(&path, state.to_string()).unwrap();
            let env = self.hub_env();
            let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            self.r.hub = start_remote_hub(&self.hub_dir(), &self.r.spoke, &env);
            self.r.cookie = login(&self.r.hub);
            wait_host(&self.r.hub, &self.r.cookie, "the host to connect", |h| {
                h["state"] == "connected"
            });
        }
        fn records(&self) -> Vec<serde_json::Value> {
            op(
                &self.hub_dir(),
                serde_json::json!({"op":"owner_prompts","run_id":self.run}),
            )["owner_prompts"]
                .as_array()
                .unwrap()
                .clone()
        }
        fn states(&self) -> Vec<String> {
            self.records()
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
        fn wait_states(&self, want: &[&str]) {
            poll_until_every(
                &format!("the queued prompt states {want:?}"),
                Duration::from_secs(60),
                Duration::from_millis(200),
                || {
                    let got = self.states();
                    if got == want {
                        Ok(())
                    } else {
                        Err(got)
                    }
                },
            );
        }
        fn detail(&self, index: usize) -> String {
            self.records()[index]["detail"].as_str().unwrap().into()
        }
        fn sends(&self) -> usize {
            count(&self.r.spoke_log, "agent prompt")
        }
        fn journal(&self) -> serde_json::Value {
            json(&std::fs::read_to_string(self.r._dir.path().join("spoke/journal.json")).unwrap())
        }
        fn link_down(&self) {
            std::fs::write(&self.r.down, "").unwrap();
            cut_relays(&self.r.pids);
        }
        /// For a short while, nothing is sent and the states do not change.
        fn stays(&self, want: &[&str], sends: usize) {
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until {
                assert_eq!(self.states(), want);
                assert_eq!(self.sends(), sends, "an unexpected prompt was typed");
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }

    /// A running remote run on a connected spoke, busy until a test says so.
    fn rig() -> Rig {
        let capture_dir = tempfile::tempdir().unwrap();
        let capture = capture_dir.path().join("typed");
        let capture_path = capture.to_str().unwrap().to_string();
        let r = remote(&[("FAKE_HERDR_PROMPT_CAPTURE", &capture_path)]);
        // Keep the capture directory alive as long as the rig.
        std::mem::forget(capture_dir);
        wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
            h["state"] == "connected"
        });
        let mut rig = Rig {
            hold: r._dir.path().join("hold-prompt"),
            run: String::new(),
            capture,
            r,
        };
        rig.panes("term_new", "w1:p9", "working");
        let ws = workstream(&rig.r.hub, &rig.r.cookie);
        let (st, v) = remote_launch(&rig.r.hub, &rig.r.cookie, &ws, "/tmp");
        assert_eq!(st, 200, "{v}");
        rig.run = v["run"]["id"].as_str().unwrap().to_string();
        wait_until("the run to be pinned and verified", || {
            let run = run_view(&rig.r.hub, &rig.r.cookie, &rig.run);
            run["status"] == "running"
                && run["verification"]["state"] == "verified"
                && run["agent_session"].is_string()
        });
        rig
    }

    #[test]
    fn a_queued_prompt_is_sent_once_through_the_spoke_journal_and_never_again() {
        let mut rig = rig();
        rig.restart_with_queue(&[("req-1", "first remote prompt"), ("req-2", "second")]);
        // Busy, so it waits and nothing is typed.
        rig.stays(&["req-1:queued", "req-2:queued"], 0);
        rig.panes("term_new", "w1:p9", "idle");
        rig.wait_states(&["req-1:submitted", "req-2:queued"]);
        assert_eq!(rig.sends(), 1);
        assert_eq!(
            std::fs::read_to_string(&rig.capture).unwrap(),
            "first remote prompt"
        );
        // The spoke journalled the key, and `Outcome` reports its result.
        let journal = rig.journal();
        assert_eq!(journal["owner-prompt:req-1"]["reply"]["ok"], true);
        assert!(journal.get("owner-prompt:req-2").is_none(), "{journal}");
        let outcome = spoke_rpc(
            &rig.r.spoke,
            serde_json::json!({"op":"outcome","request_id":"owner-prompt:req-1"}),
        );
        assert_eq!(outcome["data"]["found"], true, "{outcome}");
        assert_eq!(outcome["data"]["reply"]["ok"], true, "{outcome}");
        // The second waits behind the first until a turn is seen.
        rig.stays(&["req-1:submitted", "req-2:queued"], 1);
        rig.panes("term_new", "w1:p9", "working");
        rig.wait_states(&["req-1:delivered", "req-2:queued"]);
        // A restart keeps the records and types nothing twice.
        rig.restart_keep();
        rig.stays(&["req-1:delivered", "req-2:queued"], 1);
        // Neither the spoke journal nor the hub ledger carries a body.
        let journal =
            std::fs::read_to_string(rig.r._dir.path().join("spoke/journal.json")).unwrap();
        assert!(!journal.contains("first remote prompt"));
        let ledger = std::fs::read_to_string(ledger_file(&rig.hub_dir())).unwrap_or_default();
        assert!(!ledger.contains("first remote prompt"));
    }

    #[test]
    fn a_remote_turn_too_short_to_be_seen_working_delivers_from_the_completion_counter() {
        let mut rig = rig();
        rig.restart_with_queue(&[("req-1", "short")]);
        rig.idle_after_turns(5, 5);
        rig.wait_states(&["req-1:submitted"]);
        rig.stays(&["req-1:submitted"], 1);
        rig.idle_after_turns(7, 7);
        rig.wait_states(&["req-1:delivered"]);
        assert_eq!(rig.sends(), 1);
    }

    #[test]
    fn a_disconnected_spoke_holds_the_queue_and_the_head_reverifies_on_reconnect() {
        let mut rig = rig();
        rig.restart_with_queue(&[("req-1", "first"), ("req-2", "second")]);
        rig.panes("term_new", "w1:p9", "idle");
        rig.link_down();
        wait_host(&rig.r.hub, &rig.r.cookie, "the host to go offline", |h| {
            h["state"] == "unreachable"
        });
        // The run is idle on the host, but the host is offline: held, not sent.
        wait_until("the named offline reason", || {
            rig.detail(0).contains("Host offline")
        });
        rig.stays(&["req-1:queued", "req-2:queued"], 0);
        // While away, the pane is replaced under the same pane ID.
        rig.panes("term_other", "w1:p9", "idle");
        std::fs::remove_file(&rig.r.down).unwrap();
        wait_host(&rig.r.hub, &rig.r.cookie, "the host to reconnect", |h| {
            h["state"] == "connected"
        });
        // The head reverifies terminal identity and refuses the replacement.
        wait_until("the head to name the mismatch", || {
            !rig.detail(0).contains("Host offline")
        });
        rig.stays(&["req-1:queued", "req-2:queued"], 0);
        // Put the recorded terminal back: now it is verified and proceeds, once.
        rig.panes("term_new", "w1:p9", "idle");
        rig.wait_states(&["req-1:submitted", "req-2:queued"]);
        assert_eq!(rig.sends(), 1);
        assert_eq!(std::fs::read_to_string(&rig.capture).unwrap(), "first");
    }

    #[test]
    fn a_target_replaced_on_a_remote_cell_never_receives_the_prompt() {
        let mut rig = rig();
        rig.restart_with_queue(&[("req-1", "must not land elsewhere")]);
        // Same pane ID, different terminal.
        rig.panes("term_other", "w1:p9", "idle");
        rig.stays(&["req-1:queued"], 0);
        assert!(rig.detail(0).contains("unverified") || rig.detail(0).contains("Target"));
        // The recorded pane is gone and another pane holds an idle agent.
        rig.panes("term_new", "w1:p10", "idle");
        rig.stays(&["req-1:queued"], 0);
        assert!(!rig.capture.exists(), "text was typed into another pane");
    }

    #[test]
    fn a_lost_acknowledgment_with_the_spoke_unreachable_is_unknown_and_never_resent() {
        let mut rig = rig();
        std::fs::write(&rig.hold, "hold the successful reply").unwrap();
        rig.restart_with_queue(&[("req-1", "first"), ("req-2", "second")]);
        rig.panes("term_new", "w1:p9", "idle");
        wait_until("the successful reply to be held", || {
            rig.hold.with_extension("observed").exists()
        });
        assert_eq!(rig.sends(), 1);
        // The reply is lost and the link stays down, so the hub cannot ask.
        rig.link_down();
        std::fs::remove_file(&rig.hold).unwrap();
        rig.wait_states(&["req-1:unknown", "req-2:queued"]);
        std::fs::remove_file(&rig.r.down).unwrap();
        wait_host(&rig.r.hub, &rig.r.cookie, "the host to reconnect", |h| {
            h["state"] == "connected"
        });
        // Not sent again, and the second prompt waits behind the uncertain head.
        rig.stays(&["req-1:unknown", "req-2:queued"], 1);
        rig.restart_keep();
        rig.stays(&["req-1:unknown", "req-2:queued"], 1);
    }

    #[test]
    fn a_lost_acknowledgment_is_settled_from_the_spoke_journal_when_it_can_be_read() {
        let mut rig = rig();
        std::fs::write(&rig.hold, "hold the successful reply").unwrap();
        rig.restart_with_queue(&[("req-1", "first")]);
        rig.panes("term_new", "w1:p9", "idle");
        wait_until("the successful reply to be held", || {
            rig.hold.with_extension("observed").exists()
        });
        // Cut only this connection; the host reconnects at once and is asked.
        cut_relays(&rig.r.pids);
        std::fs::remove_file(&rig.hold).unwrap();
        rig.wait_states(&["req-1:submitted"]);
        assert!(
            rig.detail(0).contains("spoke recorded"),
            "{}",
            rig.detail(0)
        );
        rig.stays(&["req-1:submitted"], 1);
    }

    impl Rig {
        fn route_post(&self, id: &str, text: &str) -> (u16, serde_json::Value) {
            post(
                &self.r.hub,
                &self.r.cookie,
                &format!("/api/runs/{}/owner-prompts", self.run),
                &serde_json::json!({"request_id":id,"content":text}).to_string(),
            )
        }
    }

    #[test]
    fn the_owner_route_queues_for_a_remote_run_and_delivers_through_the_spoke_once() {
        let rig = rig();
        // Busy: accepted and queued, nothing typed.
        let (st, v) = rig.route_post("req-1", "routed remote prompt");
        assert_eq!(st, 200, "{v}");
        rig.wait_states(&["req-1:queued"]);
        let (st, _) = rig.route_post("req-2", "second");
        assert_eq!(st, 200);
        // A repeat of the same request ID returns the record and queues nothing.
        let (st, v) = rig.route_post("req-1", "routed remote prompt");
        assert_eq!(st, 200, "{v}");
        rig.wait_states(&["req-1:queued", "req-2:queued"]);
        rig.stays(&["req-1:queued", "req-2:queued"], 0);
        rig.panes("term_new", "w1:p9", "idle");
        rig.wait_states(&["req-1:submitted", "req-2:queued"]);
        assert_eq!(rig.sends(), 1);
        assert_eq!(
            std::fs::read_to_string(&rig.capture).unwrap(),
            "routed remote prompt"
        );
        assert_eq!(rig.journal()["owner-prompt:req-1"]["reply"]["ok"], true);
        let (st, _) = rig.route_post("req-1", "routed remote prompt");
        assert_eq!(st, 200);
        rig.stays(&["req-1:submitted", "req-2:queued"], 1);
    }

    #[test]
    fn an_offline_remote_run_refuses_a_new_prompt_with_the_host_offline_reason() {
        let rig = rig();
        let (st, _) = rig.route_post("req-1", "queued while online");
        assert_eq!(st, 200);
        rig.link_down();
        wait_host(&rig.r.hub, &rig.r.cookie, "the host to go offline", |h| {
            h["state"] == "unreachable"
        });
        // Already queued stays held with the named reason.
        wait_until("the named offline reason", || {
            rig.detail(0).contains("Host offline")
        });
        // A new prompt is refused at the gate, naming the same reason.
        let (st, v) = rig.route_post("req-2", "while offline");
        assert_ne!(st, 200, "{v}");
        assert!(v["error"].as_str().unwrap().contains("Host offline"), "{v}");
        rig.stays(&["req-1:queued"], 0);
    }

    impl Rig {
        /// Restart the hub without changing its queue.
        fn restart_keep(&mut self) {
            self.r.hub.child.kill().unwrap();
            self.r.hub.child.wait().unwrap();
            let env = self.hub_env();
            let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            self.r.hub = start_remote_hub(&self.hub_dir(), &self.r.spoke, &env);
            self.r.cookie = login(&self.r.hub);
            wait_host(&self.r.hub, &self.r.cookie, "the host to connect", |h| {
                h["state"] == "connected"
            });
        }
    }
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
