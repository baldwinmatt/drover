use super::*;
use crate::daemon::test_support::hub;
use crate::mcp::ReconnectRequired;
use crate::process_identity::ProcessIdentity;
use std::os::unix::{fs::PermissionsExt, process::CommandExt};
use std::process::{Command, Stdio};
use std::time::Instant;

const PANE: &str = "w1:p1";
const GROUP: u32 = 4242;

/// Set on a copy of this test binary to make it play a process: it starts the
/// binary named here as its child, or, given an empty value, just stays alive.
const STAND_IN: &str = "DROVER_TEST_STAND_IN";

/// A hub whose Herdr reports one Claude Code pane holding `conversation`, with
/// process group `GROUP` in its foreground.
struct Rig {
    hub: Arc<Hub>,
    dir: tempfile::TempDir,
    run: String,
}

impl Rig {
    fn new() -> Self {
        Self::with_foreground(GROUP)
    }

    fn with_foreground(group: u32) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("herdr");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
echo "$3 $4" >> '{calls}'
if [ "$3 $4" = 'api snapshot' ]; then
 printf '{{"panes":[{{"pane_id":"{PANE}","terminal_id":"term","agent":"claude","agent_session":"%s","agent_status":"idle"}},{{"pane_id":"w1:p2","terminal_id":"peer","agent":"claude","agent_session":"peer","agent_status":"idle"}}]}}\n' "$(cat '{conversation}')"
else
 echo '{{"result":{{"process_info":{{"foreground_process_group_id":{group}}}}}}}'
fi
"#,
                calls = dir.path().join("calls").display(),
                conversation = dir.path().join("conversation").display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(dir.path().join("conversation"), "first").unwrap();
        let mut hub = hub(dir.path());
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&script, "none");
        let run = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("P").unwrap();
            let workstream = store.create_workstream(&project.id, "W").unwrap();
            let pane: Pane = serde_json::from_value(serde_json::json!({
                "pane_id": PANE, "terminal_id": "term", "focused": false,
                "agent": "claude", "agent_session": "first"
            }))
            .unwrap();
            store
                .adopt_run(&workstream.id, "claude", "none", &pane)
                .unwrap()
                .id
        };
        Self { hub, dir, run }
    }

    async fn resolve(&self, pane: &str, pid: u32, group: u32) -> Option<String> {
        self.hub
            .run_for_pane_process(pane, pid, group)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn the_foreground_process_of_a_tracked_pane_gets_its_run() {
    let rig = Rig::new();
    assert_eq!(rig.resolve(PANE, GROUP, GROUP).await, Some(rig.run.clone()));
}

#[tokio::test]
async fn an_untracked_pane_gets_no_run_without_asking_herdr() {
    let rig = Rig::new();
    assert_eq!(rig.resolve("w1:p2", GROUP, GROUP).await, None);
    assert!(!rig.dir.path().join("calls").exists());
}

#[tokio::test]
async fn a_process_that_only_inherited_the_pane_gets_no_run() {
    let rig = Rig::new();
    // Another process group, as for a CLI started by the pane's agent.
    assert_eq!(rig.resolve(PANE, GROUP + 1, GROUP + 1).await, None);
    // Inside the foreground group but not leading it.
    assert_eq!(rig.resolve(PANE, GROUP + 1, GROUP).await, None);
}

#[tokio::test]
async fn a_cleared_conversation_resolves_to_its_replacement_run() {
    let rig = Rig::new();
    rig.clear("second");
    let resolved = rig.resolve(PANE, GROUP, GROUP).await.unwrap();
    assert_ne!(resolved, rig.run);
    let replacement = rig.hub.recorded_run(&resolved).unwrap();
    assert_eq!(replacement.replaces, Some(rig.run.clone()));
}

impl Rig {
    /// What a bridge naming `run` gets back for a status report.
    async fn report(&self, run: &str) -> Run {
        let request = Request::ReportStatus {
            parts: None,
            run_id: run.into(),
            message: "Working".into(),
            completed: false,
            completion_outcome: None,
            ticket_gate: None,
        };
        match self.hub.dispatch(request, None).await {
            Response::Run { run, .. } => run,
            other => panic!("{other:?}"),
        }
    }

    /// Another live run, to send messages to.
    fn live_peer(&self) -> String {
        let mut store = self.hub.store.lock().unwrap();
        let workstream = store.data.runs[0].workstream_id.clone();
        let pane: Pane = serde_json::from_value(serde_json::json!({
            "pane_id": "w1:p2", "terminal_id": "peer", "focused": false,
            "agent": "claude", "agent_session": "peer"
        }))
        .unwrap();
        store
            .adopt_run(&workstream, "claude", "none", &pane)
            .unwrap()
            .id
    }

    async fn accepted(&self, request: Request) {
        if let Response::Err { error, .. } = Box::pin(self.hub.dispatch(request, None)).await {
            panic!("{error}");
        }
    }

    fn clear(&self, conversation: &str) {
        std::fs::write(self.dir.path().join("conversation"), conversation).unwrap();
    }
}

#[tokio::test]
async fn a_launched_bridge_follows_every_clear_of_its_own_run_before_the_poll_sees_it() {
    let rig = Rig::new();
    rig.clear("second");
    let second = rig.report(&rig.run).await;
    assert_eq!(second.replaces, Some(rig.run.clone()));
    rig.clear("third");
    let third = rig.report(&rig.run).await;
    assert_eq!(third.replaces, Some(second.id));
}

/// A debug build's request frames are large. Overflowing here aborts the test
/// binary, while the default 2 MiB thread still has room to spare.
#[test]
fn a_status_report_leaves_a_quarter_of_a_test_threads_stack_free() {
    std::thread::Builder::new()
        .name("stack budget".into())
        .stack_size(1536 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let rig = Rig::new();
                    rig.clear("second");
                    rig.report(&rig.run).await;
                })
        })
        .unwrap()
        .join()
        .unwrap();
}

#[tokio::test]
async fn a_question_asked_before_the_clear_stays_on_its_own_run() {
    let rig = Rig::new();
    let question = {
        let mut store = rig.hub.store.lock().unwrap();
        store.ask_question(&rig.run, "Before?", &[]).unwrap().id
    };
    rig.clear("second");
    rig.report(&rig.run).await;
    let mut request = Request::WaitAnswer {
        run_id: rig.run.clone(),
        question_id: question,
        wait_ms: 0,
    };
    rig.hub.follow_replacement(&mut request).await;
    assert!(matches!(request, Request::WaitAnswer { run_id, .. } if run_id == rig.run));
}

#[tokio::test]
async fn a_batch_and_a_wait_from_before_the_clear_stay_on_their_own_run() {
    let rig = Rig::new();
    let (batch, wait) = {
        let mut store = rig.hub.store.lock().unwrap();
        let batch = store
            .ask_question_batch(
                &rig.run,
                "ask-1",
                serde_json::from_value(serde_json::json!([{"text": "Before?"}])).unwrap(),
            )
            .unwrap()
            .batch
            .id;
        let wait = store
            .register_wait(&rig.run, crate::waits::WaitTarget::Deadline, Some(60), None)
            .unwrap()
            .wait_id
            .unwrap();
        (batch, wait)
    };
    rig.clear("second");
    rig.report(&rig.run).await;
    for mut request in [
        Request::GetQuestionBatch {
            run_id: rig.run.clone(),
            batch_id: batch,
        },
        Request::CancelWait {
            run_id: rig.run.clone(),
            wait_id: wait,
        },
    ] {
        assert_eq!(
            rig.hub.follow_replacement(&mut request).await,
            Some(rig.run.clone())
        );
    }
}

#[tokio::test]
async fn a_run_resumed_after_it_was_replaced_acts_for_itself() {
    let rig = Rig::new();
    rig.clear("second");
    let second = rig.report(&rig.run).await;
    rig.hub.set(&rig.run, |run| {
        run.archived_ms = None;
        run.continuations
            .push(resume_attempt(&run.id, second.created_ms + 1));
    });
    assert_eq!(rig.report(&rig.run).await.id, rig.run);
}

#[tokio::test]
async fn a_replaced_run_cannot_be_continued_while_its_replacement_is_live() {
    use crate::continuation::Action;
    let rig = Rig::new();
    rig.clear("second");
    rig.report(&rig.run).await;
    rig.hub
        .store
        .lock()
        .unwrap()
        .set_run_archived(&rig.run, false, None)
        .unwrap();
    rig.hub.absences.with_gap_ms(0);
    // Resume twice: one sighting of an absence never records an exit.
    for action in [Action::Resume, Action::Resume, Action::LaunchAgain] {
        let refusal = rig.hub.continuation_preview(&rig.run, action).await;
        let refusal = refusal.unwrap_err().to_string();
        assert!(refusal.contains("different agent session"), "{refusal}");
    }
    assert_eq!(rig.hub.recorded_run(&rig.run).unwrap().exited_ms, None);
}

#[tokio::test]
async fn a_resumed_run_is_adopted_again_by_its_next_clear() {
    let rig = Rig::new();
    rig.clear("second");
    let second = rig.report(&rig.run).await;
    rig.hub.set(&second.id, |run| run.archived_ms = Some(1));
    rig.hub.set(&rig.run, |run| {
        run.archived_ms = None;
        run.continuations
            .push(resume_attempt(&run.id, second.created_ms));
    });
    rig.clear("first");
    assert_eq!(rig.resolve(PANE, GROUP, GROUP).await, Some(rig.run.clone()));
    rig.clear("third");
    let third = rig.report(&rig.run).await;
    assert_eq!(third.replaces, Some(rig.run.clone()));
    assert_eq!(rig.resolve(PANE, GROUP, GROUP).await, Some(third.id));
}

#[tokio::test]
async fn calls_that_arrive_during_a_pane_read_share_the_next_one() {
    let rig = Rig::new();
    tokio::join!(
        Box::pin(rig.report(&rig.run)),
        Box::pin(rig.report(&rig.run)),
        Box::pin(rig.report(&rig.run)),
        Box::pin(rig.report(&rig.run)),
    );
    let calls = std::fs::read_to_string(rig.dir.path().join("calls")).unwrap();
    assert_eq!(calls.lines().filter(|c| *c == "api snapshot").count(), 2);
}

#[tokio::test]
async fn a_run_cannot_wait_for_the_conversation_it_replaced() {
    let rig = Rig::new();
    rig.clear("second");
    rig.report(&rig.run).await;
    let request = Request::Wait {
        run_id: rig.run.clone(),
        target: crate::waits::WaitTarget::RunFinished {
            run_id: rig.run.clone(),
        },
        deadline_seconds: None,
    };
    match rig.hub.dispatch(request, None).await {
        Response::Err { error, .. } => assert_eq!(error, "a run cannot wait for itself"),
        other => panic!("{other:?}"),
    }
}

fn doc_report(run: &str, group: Option<crate::artifacts::ArtifactGroup>) -> Request {
    Request::ReportArtifact {
        run_id: run.into(),
        report_id: "doc-1".into(),
        reference: serde_json::from_value(
            serde_json::json!({"kind": "url", "url": "https://example.test/doc"}),
        )
        .unwrap(),
        group,
        title: "Doc".into(),
        handoff: false,
        declared_type: None,
        type_detection: None,
    }
}

#[tokio::test]
async fn an_exact_retry_across_a_clear_is_not_recorded_twice() {
    let rig = Rig::new();
    let peer = rig.live_peer();
    let calls = |run: &str| {
        vec![
            Request::AskQuestionBatch {
                run_id: run.into(),
                request_id: "ask-1".into(),
                questions: serde_json::from_value(serde_json::json!([{"text": "Ship?"}])).unwrap(),
            },
            Request::ReportPush {
                run_id: run.into(),
                report_id: "push-1".into(),
                repository: "Owner/Repo".into(),
                reference: "refs/heads/topic".into(),
                sha: None,
            },
            doc_report(run, None),
            Request::SendMessage {
                run_id: run.into(),
                to_run: peer.clone(),
                request_id: "msg-1".into(),
                text: "Done".into(),
            },
        ]
    };
    for request in calls(&rig.run) {
        rig.accepted(request).await;
    }
    rig.clear("second");
    rig.report(&rig.run).await;
    for request in calls(&rig.run) {
        rig.accepted(request).await;
    }
    let store = rig.hub.store.lock().unwrap();
    let data = &store.data;
    assert_eq!(data.question_batches.len(), 1);
    assert_eq!(data.push_reports.len(), 1);
    assert_eq!(data.artifact_data.reports.len(), 1);
    assert_eq!(data.sent_messages.len(), 1);
}

#[tokio::test]
async fn a_reused_id_with_another_payload_is_new_on_the_replacement() {
    let rig = Rig::new();
    let push = |branch: &str| Request::ReportPush {
        run_id: rig.run.clone(),
        report_id: "push-1".into(),
        repository: "owner/repo".into(),
        reference: format!("refs/heads/{branch}"),
        sha: None,
    };
    rig.accepted(push("before")).await;
    rig.clear("second");
    let second = rig.report(&rig.run).await;
    rig.accepted(push("after")).await;
    // Its retry finds the replacement's own record.
    rig.accepted(push("after")).await;
    let store = rig.hub.store.lock().unwrap();
    let owners: Vec<_> = store.data.push_reports.iter().map(|r| &r.run_id).collect();
    assert_eq!(owners, [&rig.run, &second.id]);
}

#[tokio::test]
async fn a_replaced_run_stays_history_after_its_successor_is_deleted() {
    let rig = Rig::new();
    rig.clear("second");
    let second = rig.report(&rig.run).await;
    rig.hub
        .store
        .lock()
        .unwrap()
        .data
        .runs
        .retain(|run| run.id != second.id);
    rig.hub.set(&rig.run, |run| run.archived_ms = None);
    rig.clear("third");
    assert_eq!(rig.report(&rig.run).await.id, rig.run);
    assert_eq!(rig.resolve(PANE, GROUP, GROUP).await, None);
}

#[tokio::test]
async fn an_artifact_report_without_its_group_is_another_payload() {
    let rig = Rig::new();
    let doc = |group| doc_report(&rig.run, group);
    rig.accepted(doc(Some(crate::artifacts::ArtifactGroup::Doc)))
        .await;
    rig.clear("second");
    let second = rig.report(&rig.run).await;
    rig.accepted(doc(None)).await;
    let store = rig.hub.store.lock().unwrap();
    let reports = &store.data.artifact_data.reports;
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[1].run_id, second.id);
}

fn resume_attempt(run: &str, at_ms: u64) -> crate::continuation::Attempt {
    serde_json::from_value(serde_json::json!({
        "request_id": "resume-1",
        "preview": {
            "action": "resume",
            "run_id": run,
            "settings": {
                "workflow_id": "", "workflow_revision": 0, "workflow_name": "",
                "host": "local", "cwd": "/work", "cli": "claude", "model": null,
                "instructions": "", "prompt": "", "final_prompt": ""
            },
            "target": {"backend": "tui", "session": "none", "socket": null, "machine": null},
            "spoke_id": null, "exited_ms": null, "native_session": null, "method": ""
        },
        "result_run_id": run,
        "at_ms": at_ms, "confirmed_ms": at_ms,
        "previous_pane": null, "previous_terminal": null,
        "previous_completed_ms": null,
        "previous_reported_status": null, "previous_reported_ms": null
    }))
    .unwrap()
}

#[tokio::test]
async fn a_bridge_never_reaches_a_run_that_did_not_replace_its_own() {
    let rig = Rig::new();
    let stranger = {
        let mut store = rig.hub.store.lock().unwrap();
        let workstream = store.data.runs[0].workstream_id.clone();
        store
            .create_run(&workstream, "claude", "/work", "none")
            .unwrap()
            .id
    };
    rig.clear("second");
    assert_eq!(rig.report(&stranger).await.id, stranger);
}

#[tokio::test]
async fn an_archived_run_gets_no_tools() {
    let rig = Rig::new();
    rig.hub.set(&rig.run, |run| run.archived_ms = Some(1));
    assert_eq!(rig.resolve(PANE, GROUP, GROUP).await, None);
}

#[tokio::test]
async fn an_exited_run_reopens_when_its_conversation_is_seen_back_twice() {
    let rig = Rig::new();
    rig.hub.set(&rig.run, |run| {
        run.exited_ms = Some(1);
        run.completed_ms = Some(1);
    });
    rig.hub.returns.with_gap_ms(0);
    // One sighting could predate the exit.
    assert_eq!(rig.resolve(PANE, GROUP, GROUP).await, None);
    assert_eq!(rig.resolve(PANE, GROUP, GROUP).await, Some(rig.run.clone()));
    let run = rig.hub.recorded_run(&rig.run).unwrap();
    assert_eq!((run.exited_ms, run.completed_ms), (None, None));
}

#[tokio::test]
async fn an_exited_run_stays_exited_for_another_conversation() {
    let rig = Rig::new();
    rig.hub.set(&rig.run, |run| run.exited_ms = Some(1));
    rig.hub.returns.with_gap_ms(0);
    std::fs::write(rig.dir.path().join("conversation"), "second").unwrap();
    for _ in 0..2 {
        assert_eq!(rig.resolve(PANE, GROUP, GROUP).await, None);
    }
    assert_eq!(rig.hub.recorded_run(&rig.run).unwrap().exited_ms, Some(1));
}

#[tokio::test]
async fn an_exit_from_before_a_reopen_no_longer_closes_the_run() {
    let rig = Rig::new();
    let mut run = rig.hub.recorded_run(&rig.run).unwrap();
    let identity = crate::run_controls::Identity::of(&run, "test".into());
    run.control_actions.push(
        serde_json::from_value(serde_json::json!({
            "request_id": "r", "action": "exit", "identity": identity,
            "outcome": "confirmed", "method": "test", "detail": "", "at_ms": 1
        }))
        .unwrap(),
    );
    run.exited_ms = Some(2);
    assert!(run.closed_by_exit());
    run.reopen_exited();
    assert!(!run.closed_by_exit());
}

#[test]
fn stand_in_process() {
    let Ok(child) = std::env::var(STAND_IN) else {
        return;
    };
    if child.is_empty() {
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    let mut child = spawn(stand_in(Path::new(&child), ""));
    let pid_file = std::env::current_exe().unwrap().with_file_name("child");
    let staged = pid_file.with_extension("tmp");
    std::fs::write(&staged, child.id().to_string()).unwrap();
    std::fs::rename(staged, pid_file).unwrap();
    child.wait().unwrap();
}

fn stand_in(binary: &Path, child: &str) -> Command {
    let mut command = Command::new(binary);
    command
        .args(["daemon::standing::tests::stand_in_process", "--exact"])
        .env(STAND_IN, child)
        .stdout(Stdio::null());
    command
}

/// Linux refuses to execute a just-copied binary while a process another test
/// is forking still holds the copy open for writing.
fn spawn(mut command: Command) -> std::process::Child {
    loop {
        match command.spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(20));
            }
            child => return child.unwrap(),
        }
    }
}

/// A real `claude` process leading its own group, and the `drover` it started.
struct Session {
    native: std::process::Child,
    hello: StandingHello,
    dir: tempfile::TempDir,
}

impl Session {
    fn start() -> Self {
        // Beside the test binary, not in TMPDIR: each session copies that binary
        // twice, and concurrent suites can exhaust a tmpfs quota.
        let exe = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let [claude, drover] = ["claude", "drover"].map(|name| dir.path().join(name));
        for copy in [&claude, &drover] {
            std::fs::copy(&exe, copy).unwrap();
        }
        let mut claude = stand_in(&claude, drover.to_str().unwrap());
        claude.process_group(0);
        let native = spawn(claude);
        let pid_file = dir.path().join("child");
        let deadline = Instant::now() + Duration::from_secs(30);
        while !pid_file.exists() {
            assert!(Instant::now() < deadline, "the stand-in never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        let bridge = std::fs::read_to_string(pid_file).unwrap().parse().unwrap();
        let hello = StandingHello {
            bridge: ProcessIdentity::read(bridge).unwrap(),
            native: ProcessIdentity::read(native.id()).unwrap(),
            pane_id: PANE.into(),
        };
        Self { native, hello, dir }
    }

    /// Replace a binary the way an upgrade does, by renaming over it.
    fn replace(&self, name: &str) {
        let next = self.dir.path().join("next");
        std::fs::copy(std::env::current_exe().unwrap(), &next).unwrap();
        std::fs::rename(next, self.dir.path().join(name)).unwrap();
    }

    async fn resolve(&self, rig: &Rig, hello: StandingHello) -> Result<Option<String>> {
        rig.hub
            .resolve_standing_client(hello, self.hello.bridge.pid)
            .await
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the group is the unreaped child's own.
        unsafe { libc::killpg(self.native.id() as i32, libc::SIGKILL) };
        let _ = self.native.wait();
    }
}

#[tokio::test]
async fn a_bridge_whose_binary_was_replaced_is_told_to_reconnect() {
    let session = Session::start();
    let rig = Rig::with_foreground(session.native.id());
    let hello = session.hello.clone();
    assert_eq!(
        session.resolve(&rig, hello.clone()).await.unwrap(),
        Some(rig.run.clone())
    );
    std::fs::remove_file(rig.dir.path().join("calls")).unwrap();
    session.replace("drover");
    let refused = session.resolve(&rig, hello.clone()).await.unwrap_err();
    assert!(refused.is::<ReconnectRequired>());
    assert!(
        !rig.dir.path().join("calls").exists(),
        "refused before Herdr"
    );
    // With no run there is nothing to reconnect for.
    let elsewhere = StandingHello {
        pane_id: "w1:p2".into(),
        ..hello
    };
    let refused = session.resolve(&rig, elsewhere).await.unwrap_err();
    assert!(!refused.is::<ReconnectRequired>());
}

#[tokio::test]
async fn a_changed_cli_or_a_reused_pid_is_still_refused() {
    let session = Session::start();
    let rig = Rig::with_foreground(session.native.id());
    let mut reused = session.hello.clone();
    reused.native.started[1] += 1;
    assert!(session.resolve(&rig, reused).await.is_err());
    let mut reused = session.hello.clone();
    reused.bridge.started[1] += 1;
    assert!(session.resolve(&rig, reused).await.is_err());
    session.replace("claude");
    let refused = session
        .resolve(&rig, session.hello.clone())
        .await
        .unwrap_err();
    assert!(!refused.is::<ReconnectRequired>());
}
