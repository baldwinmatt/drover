use super::*;
use crate::daemon::test_support::hub;
use std::os::unix::fs::PermissionsExt;

const PANE: &str = "w1:p1";
const GROUP: u32 = 4242;

/// A hub whose Herdr reports one Claude Code pane holding `conversation`, with
/// process group `GROUP` in its foreground.
struct Rig {
    hub: Arc<Hub>,
    dir: tempfile::TempDir,
    run: String,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("herdr");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
echo "$3 $4" >> '{calls}'
if [ "$3 $4" = 'api snapshot' ]; then
 printf '{{"panes":[{{"pane_id":"{PANE}","terminal_id":"term","agent":"claude","agent_session":"%s","agent_status":"idle"}}]}}\n' "$(cat '{conversation}')"
else
 echo '{{"result":{{"process_info":{{"foreground_process_group_id":{GROUP}}}}}}}'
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
    std::fs::write(rig.dir.path().join("conversation"), "second").unwrap();
    let resolved = rig.resolve(PANE, GROUP, GROUP).await.unwrap();
    assert_ne!(resolved, rig.run);
    let replacement = rig.hub.recorded_run(&resolved).unwrap();
    assert_eq!(replacement.replaces, Some(rig.run.clone()));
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
