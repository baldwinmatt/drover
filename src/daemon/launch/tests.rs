use super::*;
use crate::daemon::test_support::hub;

fn unsent_workflow(hub: &Hub) -> String {
    let mut store = hub.store.lock().unwrap();
    let p = store.create_project("P").unwrap();
    let ws = store.create_workstream(&p.id, "W").unwrap();
    let run = store.create_run(&ws.id, "claude", "/tmp", "none").unwrap();
    store
        .update_run(&run.id, |r| {
            r.status = RunStatus::Running;
            r.launch = Some(crate::workflow::EffectiveLaunch {
                agent_kind: Default::default(),
                workstream_id: ws.id,
                workflow_id: "frozen".into(),
                workflow_revision: 1,
                workflow_name: "F".into(),
                host: LOCAL_HOST.into(),
                cwd: r.cwd.clone(),
                cli: r.cli.clone(),
                model: None,
                instructions: String::new(),
                prompt: "task".into(),
                final_prompt: "task".into(),
            });
        })
        .unwrap();
    run.id
}

#[tokio::test]
async fn persisted_workflow_with_terminal_controls_is_not_submitted() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let id = unsent_workflow(&hub);
    hub.set(&id, |run| {
        run.launch.as_mut().unwrap().final_prompt.push('\x1b')
    });
    hub.submit_workflow_prompt_before(&id, tokio::time::Instant::now())
        .await;
    let run = hub.recorded_run(&id).unwrap();
    assert!(
        run.detail.contains("contains a control character"),
        "{}",
        run.detail
    );
    assert!(run.launch_prompt_outcome.is_none());
}

#[tokio::test]
async fn remote_workflow_prompt_does_not_wait_for_local_interaction_gate() {
    let dir = tempfile::tempdir().unwrap();
    let h = hub(dir.path());
    let id = unsent_workflow(&h);
    h.set(&id, |r| r.host = "unconfigured-remote".into());
    let _local_input = h.interactions.lock().await;
    tokio::time::timeout(
        Duration::from_millis(300),
        h.submit_workflow_prompt_before(&id, tokio::time::Instant::now()),
    )
    .await
    .expect("remote workflow queued behind local input");
    assert!(h
        .recorded_run(&id)
        .unwrap()
        .detail
        .contains("endpoint unavailable"));
}

#[tokio::test]
async fn first_prompt_timeout_without_conversation_does_not_offer_restart() {
    let dir = tempfile::tempdir().unwrap();
    let h = hub(dir.path());
    let id = unsent_workflow(&h);
    h.submit_workflow_prompt_before(&id, tokio::time::Instant::now())
        .await;
    let run = h.recorded_run(&id).unwrap();
    assert!(run.detail.contains("deadline"));
    assert!(!run.detail.contains("restart"), "{}", run.detail);
    assert!(run.detail.contains("no recorded agent conversation"));
}

#[tokio::test]
async fn first_prompt_declined_resume_and_endpoint_are_diagnosed() {
    let dir = tempfile::tempdir().unwrap();
    let h = hub(dir.path());
    let id = unsent_workflow(&h);
    h.resume_first_prompt(&id);
    assert!(h
        .recorded_run(&id)
        .unwrap()
        .detail
        .contains("no recorded agent conversation"));
    h.set(&id, |r| {
        r.agent_session = Some("recorded".into());
        r.host = "unconfigured".into();
        r.detail.clear();
    });
    h.resume_first_prompt(&id);
    assert!(h
        .recorded_run(&id)
        .unwrap()
        .detail
        .starts_with("Workflow prompt was not sent:"));
    h.set(&id, |r| r.detail.clear());
    h.submit_workflow_prompt_before(&id, tokio::time::Instant::now())
        .await;
    assert!(h
        .recorded_run(&id)
        .unwrap()
        .detail
        .starts_with("Workflow prompt was not sent:"));
    assert!(h.recorded_run(&id).unwrap().launch_prompt_outcome.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn first_prompt_recovery_coalesces_tasks_and_releases_admission() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let id = {
        let mut store = hub.store.lock().unwrap();
        let p = store.create_project("P").unwrap();
        let ws = store.create_workstream(&p.id, "W").unwrap();
        let run = store
            .create_run(&ws.id, "claude", "/synthetic", "none")
            .unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.agent_session = Some("recorded".into());
                r.launch = Some(crate::workflow::EffectiveLaunch {
                    agent_kind: Default::default(),
                    workstream_id: ws.id,
                    workflow_id: "frozen".into(),
                    workflow_revision: 1,
                    workflow_name: "F".into(),
                    host: LOCAL_HOST.into(),
                    cwd: r.cwd.clone(),
                    cli: r.cli.clone(),
                    model: None,
                    instructions: String::new(),
                    prompt: "exact task".into(),
                    final_prompt: "exact task".into(),
                });
            })
            .unwrap();
        run.id
    };
    // Startup and reconciliation can request the same recovery without
    // creating a queue of readiness tasks or authorizing more input.
    hub.resume_first_prompt(&id);
    hub.resume_first_prompt(&id);
    assert_eq!(Arc::strong_count(&hub), 2, "duplicate readiness task");
    assert_eq!(hub.resuming_prompts.lock().unwrap().len(), 1);
    hub.set(&id, |r| r.status = RunStatus::Failed);
    tokio::task::yield_now().await;
    assert_eq!(
        Arc::strong_count(&hub),
        1,
        "readiness task retained the hub after exit"
    );
    assert!(hub.resuming_prompts.lock().unwrap().is_empty());
    hub.resume_first_prompt(&id);
    assert!(hub.resuming_prompts.lock().unwrap().is_empty());
}

#[test]
fn the_screen_hold_names_what_is_in_the_way() {
    let rule = "───";
    let input = format!("{rule}\n› Ask Codex to do anything\n{rule}\n");
    let reconnecting = format!("• Reconnecting to server… (4s)\n{input}  ⌃c quit\n");
    for (screen, hold) in [
        (Some(input.as_str()), None),
        (Some(reconnecting.as_str()), Some(ScreenHold::Reconnecting)),
        (Some("> 1. Sign in"), Some(ScreenHold::NoInputLine)),
        (None, Some(ScreenHold::NoInputLine)),
    ] {
        assert_eq!(ScreenHold::of("codex", screen), hold, "{screen:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_task_waits_for_the_input_line_past_a_sign_in_screen_herdr_calls_idle() {
    assert_task_waits_for_the_input_line(
        "codex",
        "Welcome to Codex\n> 1. Sign in with ChatGPT\n  Press enter to continue\n",
        "  Finish signing in via your browser\n",
        "› Ask Codex to do anything\n  ? for shortcuts\n",
    )
    .await;
    assert_task_waits_for_the_input_line(
        "claude",
        " Select login method:\n ❯ 1. Claude account with subscription\n",
        " Security notes:\n Press Enter to continue\n",
        "───\n❯\u{a0}Try \"fix lint errors\"\n───\n",
    )
    .await;
    assert_task_waits_for_the_input_line(
        "opencode",
        "~/work % opencode\nStarting background server...\n",
        "Error: Server process exited with code 1\n",
        "  ┃  Ask anything…\n  ┃  Build\n  ╹▀▀▀▀\n",
    )
    .await;
}

async fn assert_task_waits_for_the_input_line(
    cli: &str,
    sign_in: &str,
    browser: &str,
    ready: &str,
) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("herdr");
    let screen = dir.path().join("screen");
    let calls = dir.path().join("calls");
    std::fs::write(&script, format!(r#"#!/bin/sh
case "$3 $4" in
'api snapshot') printf '%s\n' '{{"panes":[{{"pane_id":"w1:p9","terminal_id":"term","workspace_id":"w1","agent":"{cli}","agent_status":"idle"}}]}}' ;;
'agent read') echo read >> '{calls}'; cat '{screen}' ;;
*) echo "$4" >> '{calls}'; echo '{{"result":{{}}}}' ;;
esac
"#, calls = calls.display(), screen = screen.display())).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(&screen, sign_in).unwrap();
    let mut h = hub(dir.path());
    Arc::get_mut(&mut h).unwrap().herdr = HerdrClient::fixture_script(&script, "none");
    let id = unsent_workflow(&h);
    h.set(&id, |r| {
        r.cli = cli.into();
        r.pane_id = Some("w1:p9".into());
        r.terminal_id = Some("term".into());
    });

    h.submit_workflow_prompt_before(&id, tokio::time::Instant::now())
        .await;
    let run = h.recorded_run(&id).unwrap();
    assert!(run.launch_prompt_outcome.is_none());
    assert!(run.detail.starts_with("Workflow prompt was not sent:"));
    assert!(
        run.detail
            .ends_with(&ScreenHold::NoInputLine.timeout_hint(cli)),
        "{}",
        run.detail
    );
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), "read\n");

    // A screen that cannot be read is not a ready one.
    std::fs::remove_file(&screen).unwrap();
    h.set(&id, |r| r.detail.clear());
    h.submit_workflow_prompt_before(&id, tokio::time::Instant::now())
        .await;
    assert!(h.recorded_run(&id).unwrap().launch_prompt_outcome.is_none());
    std::fs::write(&screen, browser).unwrap();
    h.set(&id, |r| r.detail.clear());

    let worker = h.clone();
    let worker_id = id.clone();
    let task = tokio::spawn(async move {
        worker
            .submit_workflow_prompt_before(
                &worker_id,
                tokio::time::Instant::now() + Duration::from_secs(30),
            )
            .await;
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        while std::fs::read_to_string(&calls).unwrap().lines().count() < 4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let waiting = h.recorded_run(&id).unwrap();
    assert!(waiting.launch_prompt_outcome.is_none());
    assert!(!waiting.detail.contains("sign-in"), "{}", waiting.detail);
    let shown = h.view(waiting, &h.host_panes(LOCAL_HOST).await).await;
    assert_eq!(
        shown.run.detail,
        ScreenHold::NoInputLine.waiting_detail(cli)
    );
    std::fs::write(&screen, ready).unwrap();
    task.await.unwrap();
    let sent = h.recorded_run(&id).unwrap();
    assert_eq!(sent.launch_prompt_outcome, Some(InputOutcome::Submitted));
    assert!(!sent.detail.contains("sign-in"), "{}", sent.detail);
    let calls = std::fs::read_to_string(&calls).unwrap();
    assert_eq!(calls.lines().filter(|line| *line != "read").count(), 1);

    assert!(h.screen_holds.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn first_prompt_deadline_withholds_late_readiness_then_guarded_restart_sends_once() {
    use std::os::unix::fs::PermissionsExt;
    for gate in ["interaction", "probe"] {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("herdr");
        let release = dir.path().join("release");
        let observed = dir.path().join("observed");
        let calls = dir.path().join("calls");
        let prompt_observed = dir.path().join("prompt-observed");
        let prompt_release = dir.path().join("prompt-release");
        std::fs::write(&script, format!(r#"#!/bin/sh
if [ "$3 $4" = 'api snapshot' ]; then
 touch '{}'
 while [ ! -f '{}' ]; do sleep 0.01; done
 printf '%s\n' '{{"panes":[{{"pane_id":"w1:p9","terminal_id":"term","workspace_id":"w1","agent":"claude","agent_session":"recorded","agent_status":"idle"}}]}}'
elif [ "$3 $4" = 'agent read' ]; then
 printf '───\n❯\n───\n'
else
 printf '%s\n' "$3 $4" >> '{}'
 touch '{}'
 while [ ! -f '{}' ]; do sleep 0.01; done
 printf '%s\n' '{{"result":{{}}}}'
fi
"#, observed.display(), release.display(), calls.display(), prompt_observed.display(), prompt_release.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut h = hub(dir.path());
        Arc::get_mut(&mut h).unwrap().herdr = HerdrClient::fixture_script(&script, "none");
        let id = {
            let mut store = h.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let ws = store.create_workstream(&p.id, "W").unwrap();
            let run = store
                .create_run(&ws.id, "claude", "/synthetic", "none")
                .unwrap();
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.agent_session = Some("recorded".into());
                    r.launch = Some(crate::workflow::EffectiveLaunch {
                        agent_kind: Default::default(),
                        workstream_id: ws.id,
                        workflow_id: "frozen".into(),
                        workflow_revision: 1,
                        workflow_name: "F".into(),
                        host: LOCAL_HOST.into(),
                        cwd: r.cwd.clone(),
                        cli: r.cli.clone(),
                        model: None,
                        instructions: String::new(),
                        prompt: "exact task".into(),
                        final_prompt: "exact task".into(),
                    });
                })
                .unwrap();
            run.id
        };
        h.set(&id, |r| {
            r.pane_id = Some("w1:p9".into());
            r.terminal_id = Some("term".into());
        });
        let guard = if gate == "interaction" {
            std::fs::write(&release, "ready").unwrap();
            Some(h.interactions.lock().await)
        } else {
            None
        };
        let deadline = tokio::time::Instant::now() + Duration::from_millis(10);
        let worker_h = h.clone();
        let worker_id = id.clone();
        let task = tokio::spawn(async move {
            worker_h
                .submit_workflow_prompt_before(&worker_id, deadline)
                .await;
        });
        tokio::task::yield_now().await;
        if gate == "probe" {
            tokio::time::timeout(Duration::from_secs(30), async {
                while !observed.exists() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
        }
        tokio::time::sleep_until(deadline).await;
        std::fs::write(&release, "ready").unwrap();
        drop(guard);
        task.await.unwrap();
        assert!(
            h.recorded_run(&id).unwrap().launch_prompt_outcome.is_none(),
            "{gate}"
        );
        assert!(
            h.recorded_run(&id).unwrap().detail.contains("deadline"),
            "{gate}"
        );
        assert!(
            !calls.exists(),
            "late verified readiness must not send input"
        );
        // Documented recovery: ready the pane, then restart for the same
        // guarded durable task; never manually enter the displayed task.
        let mut restarted = hub(dir.path());
        Arc::get_mut(&mut restarted).unwrap().herdr = HerdrClient::fixture_script(&script, "none");
        restarted.resume_first_prompt(&id);
        tokio::time::timeout(Duration::from_secs(30), async {
            while !prompt_observed.exists() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        let sending_bytes = std::fs::read(dir.path().join("state.json")).unwrap();
        let sending: crate::state::StateData = serde_json::from_slice(&sending_bytes).unwrap();
        let row = sending.runs.iter().find(|r| r.id == id).unwrap();
        assert_eq!(row.launch_prompt_outcome, Some(InputOutcome::Sending));
        assert!(
            !row.detail.contains("restart"),
            "Sending must retire timeout instructions durably"
        );
        assert!(!row.detail.contains("was not sent"));
        // This exact durable Sending snapshot is what a killed hub leaves.
        // Reopening it must show unknown delivery without stale guidance or replay.
        let interrupted_dir = tempfile::tempdir().unwrap();
        std::fs::write(interrupted_dir.path().join("state.json"), sending_bytes).unwrap();
        let interrupted = hub(interrupted_dir.path());
        let row = interrupted.recorded_run(&id).unwrap();
        assert_eq!(
            row.launch_prompt_outcome,
            Some(InputOutcome::DeliveryUnknown)
        );
        assert!(!row.detail.contains("restart"));
        interrupted.resume_first_prompt(&id);
        assert!(interrupted.resuming_prompts.lock().unwrap().is_empty());
        std::fs::write(&prompt_release, "reply").unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            while restarted.recorded_run(&id).unwrap().launch_prompt_outcome
                != Some(InputOutcome::Submitted)
            {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        let mut again = hub(dir.path());
        Arc::get_mut(&mut again).unwrap().herdr = HerdrClient::fixture_script(&script, "none");
        assert!(
            !again.recorded_run(&id).unwrap().detail.contains("restart"),
            "Submitted must not retain timeout instructions"
        );
        again.resume_first_prompt(&id);
        assert!(
            again.resuming_prompts.lock().unwrap().is_empty(),
            "Submitted prompt admitted another recovery task"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
    }
}

#[tokio::test]
async fn placement_names_why_grouping_does_not_apply_without_calling_herdr() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let mut run = {
        let mut store = hub.store.lock().unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        store.create_run(&w.id, "claude", "/tmp", "none").unwrap()
    };
    // The Herdr binary does not exist: any call to it would be an
    // `unavailable` refusal, not the reasons asserted here.
    let herdr = Herdr::Local(hub.herdr.clone());
    run.workstream_id = "workstream_gone".into();
    match hub.workspace_placement(&run, &herdr).await {
        Placement::Ungrouped(reason) => assert_eq!(reason, "the run has no workstream"),
        _ => panic!("a run with no workstream keeps today's placement"),
    }
    run.herdr_target = Some(crate::herdr::HerdrTarget {
        backend: crate::herdr::HerdrBackend::Core,
        session: "none".into(),
        socket: None,
        machine: None,
    });
    match hub.workspace_placement(&run, &herdr).await {
        Placement::Refused(reason) => assert!(reason.contains("Herdr Core"), "{reason}"),
        _ => panic!("Herdr Core stays disabled with a named reason"),
    }
}

#[tokio::test]
async fn placement_refuses_an_unreachable_herdr_with_its_reason() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let run = {
        let mut store = hub.store.lock().unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        store.create_run(&w.id, "claude", "/tmp", "none").unwrap()
    };
    match hub
        .workspace_placement(&run, &Herdr::Local(hub.herdr.clone()))
        .await
    {
        Placement::Refused(reason) => {
            assert!(reason.contains("Herdr unavailable"), "{reason}")
        }
        _ => panic!("an unusable Herdr must not fall back to another workspace"),
    }
}

/// Live proof against a real Herdr, never run by default. Set
/// `DROVER_LIVE_HERDR_SESSION=drover-ff21-<unique>`: a NEW session name that
/// this test starts, uses and deletes. Run with
/// `cargo test --locked --lib live_herdr_workspace_proof -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "needs a real Herdr and an isolated session name"]
async fn live_herdr_workspace_proof() {
    use std::process::{Command, Stdio};
    let session = std::env::var("DROVER_LIVE_HERDR_SESSION").expect("session name");
    assert!(
        session.starts_with("drover-ff21-") && session.len() > 14,
        "refusing a session name that could be the owner's"
    );
    let herdr = |args: &[&str]| {
        let out = Command::new("herdr")
            .args(["--session", &session])
            .args(args)
            .env_remove("HERDR_SESSION")
            .env_remove("HERDR_SOCKET_PATH")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    // Reaps the server child on every path, including a failed assertion.
    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let start_server = || {
        let child = Command::new("herdr")
            .args(["--session", &session, "server"])
            .env_remove("HERDR_SESSION")
            .env_remove("HERDR_SOCKET_PATH")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        for _ in 0..100 {
            if herdr(&["api", "snapshot"]).contains("session_snapshot") {
                return Server(child);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        drop(Server(child));
        panic!("the named Herdr server did not start");
    };
    // Deletes the named session on every path, including a failed assertion.
    struct Teardown(String);
    impl Drop for Teardown {
        fn drop(&mut self) {
            for args in [
                vec!["--session", &self.0, "server", "stop"],
                vec!["session", "delete", &self.0],
            ] {
                let _ = Command::new("herdr")
                    .args(args)
                    .env_remove("HERDR_SESSION")
                    .env_remove("HERDR_SOCKET_PATH")
                    .output();
            }
        }
    }
    let _teardown = Teardown(session.clone());
    let mut server = start_server();
    let dir = tempfile::tempdir().unwrap();
    let open_hub = || {
        let mut h = hub(dir.path());
        {
            let mut store = h.store.lock().unwrap();
            store.data.local_herdr_target = Some(crate::herdr::HerdrTarget::tui(&session));
            store.save().unwrap();
        }
        Arc::get_mut(&mut h).unwrap().herdr = HerdrClient::new("herdr", session.as_str());
        h
    };
    let marked = || -> Vec<(String, String)> {
        let snapshot: serde_json::Value =
            serde_json::from_str(&herdr(&["api", "snapshot"])).unwrap();
        snapshot["result"]["snapshot"]["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["label"].as_str().unwrap_or("").contains("[drover:"))
            .map(|w| {
                (
                    w["workspace_id"].as_str().unwrap().to_string(),
                    w["label"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };
    let id_of = |placement: Placement| match placement {
        Placement::Workspace(id) => id,
        Placement::Ungrouped(r) => panic!("ungrouped: {r}"),
        Placement::Refused(r) => panic!("refused: {r}"),
    };
    let hub1 = open_hub();
    let run = {
        let mut store = hub1.store.lock().unwrap();
        let p = store.create_project("Live proof project").unwrap();
        let w = store.create_workstream(&p.id, "Live proof work").unwrap();
        store.create_run(&w.id, "claude", "/tmp", &session).unwrap()
    };
    let endpoint = Herdr::Local(hub1.herdr.clone());

    // 1. Concurrent creates: three launches, one workspace.
    let (a, b, c) = tokio::join!(
        hub1.workspace_placement(&run, &endpoint),
        hub1.workspace_placement(&run, &endpoint),
        hub1.workspace_placement(&run, &endpoint)
    );
    let (a, b, c) = (id_of(a), id_of(b), id_of(c));
    assert!(a == b && b == c, "{a} {b} {c}");
    let created = marked();
    assert_eq!(created.len(), 1, "{created:?}");
    println!(
        "LIVE create + concurrent: one workspace {a} labelled {:?}",
        created[0].1
    );

    // 2. Restart persistence: stop and restart the Herdr server and the hub.
    herdr(&["server", "stop"]);
    let _ = server.0.wait();
    server = start_server();
    let after_restart = marked();
    println!("LIVE Herdr restart: workspaces with a marker afterwards: {after_restart:?}");
    drop(endpoint);
    drop(hub1);
    let hub2 = open_hub();
    let endpoint = Herdr::Local(hub2.herdr.clone());
    assert_eq!(
        after_restart, created,
        "the label token survives a Herdr restart"
    );
    assert_eq!(id_of(hub2.workspace_placement(&run, &endpoint).await), a);
    assert_eq!(marked().len(), 1, "the reopened hub reused the binding");
    println!("LIVE hub reopened from its state file: reused {a}");

    // 3. A relabelled workspace is refused, never adopted.
    herdr(&["workspace", "rename", &a, "Not Drover's"]);
    match hub2.workspace_placement(&run, &endpoint).await {
        Placement::Refused(reason) => println!("LIVE relabelled workspace refused: {reason}"),
        _ => panic!("a relabelled workspace must be refused"),
    }
    herdr(&["workspace", "rename", &a, &created[0].1]);
    assert_eq!(id_of(hub2.workspace_placement(&run, &endpoint).await), a);

    // 4. ID reuse after close. Herdr restarts its IDs once no workspace is
    // left: close the bound workspace, restart, and an unrelated workspace
    // takes the bound ID. It is present with another marker, so it is refused.
    herdr(&["workspace", "close", &a]);
    herdr(&["server", "stop"]);
    let _ = server.0.wait();
    server = start_server();
    herdr(&[
        "workspace",
        "create",
        "--cwd",
        "/tmp",
        "--label",
        "Unrelated",
        "--no-focus",
    ]);
    let snapshot: serde_json::Value = serde_json::from_str(&herdr(&["api", "snapshot"])).unwrap();
    let unrelated = snapshot["result"]["snapshot"]["workspaces"][0]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();
    println!("LIVE closed {a}; after a Herdr restart an unrelated workspace is {unrelated} (ID reused: {})", unrelated == a);
    assert_eq!(unrelated, a, "Herdr reuses the ID");
    match hub2.workspace_placement(&run, &endpoint).await {
        Placement::Refused(reason) => println!("LIVE reused ID refused: {reason}"),
        _ => panic!("a reused ID must be refused, not adopted"),
    }
    assert_eq!(marked().len(), 0, "nothing was created or relabelled");
    herdr(&["workspace", "close", &unrelated]);
    let again = id_of(hub2.workspace_placement(&run, &endpoint).await);
    println!("LIVE after the unrelated workspace closed, recreated as {again}");
    let tokens: Vec<String> = hub2
        .store
        .lock()
        .unwrap()
        .data
        .herdr_workspaces
        .iter()
        .map(|b| b.token.clone())
        .collect();
    assert_eq!(tokens.len(), 1);
    assert!(
        !created[0].1.contains(&tokens[0]),
        "a new marker was minted"
    );
    assert!(hub2
        .store
        .lock()
        .unwrap()
        .ledger_events()
        .unwrap()
        .iter()
        .any(|e| e.kind == "workspace_recreated"));

    herdr(&["server", "stop"]);
    let _ = server.0.wait();
    let deleted = Command::new("herdr")
        .args(["session", "delete", &session])
        .env_remove("HERDR_SESSION")
        .env_remove("HERDR_SOCKET_PATH")
        .output()
        .unwrap();
    println!(
        "LIVE session delete: {}",
        String::from_utf8_lossy(&deleted.stdout)
    );
}

// ---- pre-Herdr refusals of a resume never prove the run never started ----

/// A stored run: the first agent ran (it has a conversation), and for a resume
/// its latest continuation is a resume request.
fn refusal_case(hub: &Hub, resume: bool, edit: impl FnOnce(&mut Run)) -> Run {
    let mut store = hub.store.lock().unwrap();
    let project = store.create_project("P").unwrap();
    let ws = store.create_workstream(&project.id, "W").unwrap();
    let run = store.create_run(&ws.id, "claude", "/tmp", "none").unwrap();
    store
        .update_run(&run.id, |r| {
            r.agent_session = Some("first-agent".into());
            if resume {
                r.continuations.push(
                    serde_json::from_value(serde_json::json!({
                        "request_id": "resume-1",
                        "preview": {
                            "action": "resume",
                            "run_id": r.id,
                            "settings": {
                                "workflow_id": "", "workflow_revision": 0, "workflow_name": "",
                                "host": "local", "cwd": "/tmp", "cli": "claude", "model": null,
                                "instructions": "", "prompt": "", "final_prompt": ""
                            },
                            "target": {"backend": "tui", "session": "none", "socket": null, "machine": null},
                            "spoke_id": null, "exited_ms": null, "native_session": null, "method": ""
                        },
                        "result_run_id": r.id,
                        "at_ms": 1,
                        "previous_pane": null, "previous_terminal": null,
                        "previous_completed_ms": null,
                        "previous_reported_status": null, "previous_reported_ms": null
                    }))
                    .unwrap(),
                );
            }
            edit(r);
        })
        .unwrap();
    store
        .data
        .runs
        .iter()
        .find(|r| r.id == run.id)
        .unwrap()
        .clone()
}

/// Launches a fresh run and a resume of one, each refused before anything
/// reaches Herdr for the same reason. The fresh one is proven never started; the
/// resume is not, because its first agent ran.
async fn assert_refusal_proof(hub: &Hub, reason: &str, edit: impl Fn(&mut Run)) {
    for resume in [false, true] {
        let run = refusal_case(hub, resume, &edit);
        hub.start_launch(run.clone()).await;
        let after = hub.recorded_run(&run.id).unwrap();
        assert_eq!(
            after.status,
            RunStatus::Failed,
            "{reason}: {}",
            after.detail
        );
        assert!(
            after.detail.contains(reason),
            "expected {reason:?} in {:?}",
            after.detail
        );
        assert_eq!(
            after.proven_never_started(),
            !resume,
            "{reason}: resume={resume}: a refused resume must not prove its first agent never ran"
        );
    }
}

fn herdr_script(dir: &std::path::Path, snapshot: &str) -> HerdrClient {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("herdr");
    std::fs::write(&bin, format!("#!/bin/sh\necho '{snapshot}'\n")).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    HerdrClient::fixture_script(&bin, "none")
}

#[tokio::test]
async fn a_resume_refused_for_an_unusable_endpoint_is_not_proven_never_started() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    assert_refusal_proof(&hub, "unknown host", |r| r.host = "unconfigured".into()).await;
}

#[tokio::test]
async fn a_resume_refused_by_workspace_placement_is_not_proven_never_started() {
    let dir = tempfile::tempdir().unwrap();
    // The Herdr binary does not exist, so placement refuses the launch.
    let hub = hub(dir.path());
    assert_refusal_proof(&hub, "Herdr unavailable", |_| {}).await;
}

#[tokio::test]
async fn a_resume_refused_with_panes_unavailable_is_not_proven_never_started() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    // No workstream: placement is ungrouped and the pane list is needed.
    assert_refusal_proof(&hub, "Herdr unavailable", |r| {
        r.workstream_id = "workstream_gone".into()
    })
    .await;
}

#[tokio::test]
async fn a_resume_refused_for_no_workspace_is_not_proven_never_started() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = hub(dir.path());
    Arc::get_mut(&mut hub).unwrap().herdr = herdr_script(dir.path(), r#"{"panes":[]}"#);
    assert_refusal_proof(&hub, "no workspace to launch into", |r| {
        r.workstream_id = "workstream_gone".into()
    })
    .await;
}

const ONE_WORKSPACE: &str = r#"{"panes":[{"pane_id":"p0","workspace_id":"w1"}]}"#;

#[tokio::test]
async fn a_resume_refused_for_mcp_setup_is_not_proven_never_started() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = hub(dir.path());
    {
        let hub = Arc::get_mut(&mut hub).unwrap();
        hub.herdr = herdr_script(dir.path(), ONE_WORKSPACE);
        // A regular file where the MCP directory must be created.
        std::fs::write(dir.path().join("mcp"), "not a directory").unwrap();
    }
    assert_refusal_proof(&hub, "could not prepare MCP configuration", |r| {
        r.workstream_id = "workstream_gone".into()
    })
    .await;
}

#[tokio::test]
async fn a_resume_refused_for_a_launch_line_over_the_limit_is_not_proven_never_started() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = hub(dir.path());
    Arc::get_mut(&mut hub).unwrap().herdr = herdr_script(dir.path(), ONE_WORKSPACE);
    assert_refusal_proof(&hub, "over the", |r| {
        r.workstream_id = "workstream_gone".into();
        r.launch = Some(crate::workflow::EffectiveLaunch {
            agent_kind: Default::default(),
            workstream_id: "workstream_gone".into(),
            workflow_id: "frozen".into(),
            workflow_revision: 1,
            workflow_name: "F".into(),
            host: LOCAL_HOST.into(),
            cwd: "/tmp".into(),
            cli: "claude".into(),
            model: Some("m".repeat(200_000)),
            instructions: String::new(),
            prompt: "task".into(),
            final_prompt: "task".into(),
        });
    })
    .await;
}

#[tokio::test]
async fn a_resume_refused_by_remote_mcp_preparation_is_not_proven_never_started() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    // A synthetic spoke: it answers the hello, lists one workspace, and refuses prepare_run.
    let ssh = dir.path().join("ssh");
    std::fs::write(
        &ssh,
        format!(
            r#"#!/bin/sh
while IFS= read -r line; do
 case "$line" in
 *'"op":"hello"'*) printf '%s\n' '{{"ok":true,"data":{{"protocol":{},"spoke_id":"spoke-1","herdr_session":"remote","herdr_target":{{"backend":"tui","session":"remote","socket":null,"machine":null}}}}}}' ;;
 *'"op":"panes"'*) printf '%s\n' '{{"ok":true,"data":[{{"pane_id":"p0","workspace_id":"w1","tab_id":null,"terminal_id":null,"focused":false,"agent_status":null,"agent":null,"agent_session":null,"cwd":null}}]}}' ;;
 *'"op":"prepare_run"'*) printf '%s\n' '{{"ok":false,"error":{{"kind":"synthetic","message":"synthetic prepare failure"}}}}' ;;
 *) printf '%s\n' '{{"ok":true,"data":null}}' ;;
 esac
done
"#,
            crate::spoke::PROTOCOL
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let target = crate::herdr::HerdrTarget::tui("remote");
    {
        let mut store = hub.store.lock().unwrap();
        store.data.hosts.push(crate::state::HostRecord {
            id: "far".into(),
            target: "unused".into(),
            spoke_id: Some("spoke-1".into()),
            link_status: None,
            herdr_target: Some(target.clone()),
        });
    }
    let status = crate::host::LinkStatus {
        herdr_target: Some(target.clone()),
        state: crate::host::HostState::Connected,
        detail: String::new(),
        spoke_id: Some("spoke-1".into()),
        herdr_session: Some("remote".into()),
        last_seen_ms: Some(1),
        down_since_ms: None,
        outage: 0,
        dismissed_outage: None,
    };
    hub.remotes.lock().unwrap().insert(
        "far".into(),
        crate::host::Link::new(
            crate::host::RemoteConfig {
                id: "far".into(),
                target: "unused".into(),
                ssh_bin: ssh.to_string_lossy().into_owned(),
                remote_drover: "unused".into(),
                spoke_socket: None,
            },
            Some("spoke-1".into()),
            Some(status),
            Box::new(|_| Ok(())),
            Box::new(|_| Ok(())),
        ),
    );
    assert_refusal_proof(&hub, "could not prepare execution-host MCP", |r| {
        r.host = "far".into();
        r.spoke_id = Some("spoke-1".into());
        r.herdr_target = Some(target.clone());
        r.herdr_session = "remote".into();
        r.workstream_id = "workstream_gone".into();
    })
    .await;
}
