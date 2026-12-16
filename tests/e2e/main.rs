//! End to end: real `drover hub` process, raw HTTP, fake Herdr fixture.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

mod agents;
mod artifacts;
mod authentication;
mod common;
mod doctor;
mod github;
mod history;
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
