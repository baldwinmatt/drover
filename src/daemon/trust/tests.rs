use super::*;
use crate::daemon::test_support::hub;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

#[tokio::test]
async fn disconnected_trust_decision_becomes_delivery_unknown_without_restart() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("herdr");
    let calls = dir.path().join("keys");
    let screen = "Directory: /tmp\nQuick safety check: Is this a project you created?\n\n ❯ No, exit\n   Yes, I trust this folder\n";
    std::fs::write(&bin, format!(r#"#!/bin/sh
case "$3 $4" in
'api snapshot') echo '{{"panes":[{{"pane_id":"p","terminal_id":"t","agent":"claude","agent_status":"blocked"}}]}}';;
'agent read') cat <<'SCREEN'
{screen}SCREEN
;;
'agent send-keys') echo keys >> '{}'; exec sleep 600;;
esac
"#, calls.display())).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut hub = hub(dir.path());
    Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
    let run = {
        let mut store = hub.store.lock().unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        let run = store.create_run(&w.id, "claude", "/tmp", "none").unwrap();
        store
            .update_run(&run.id, |r| {
                r.pane_id = Some("p".into());
                r.terminal_id = Some("t".into());
                r.awaiting_owner = Some("trust_folder".into());
            })
            .unwrap()
    };
    let request_id = trust_id(&run, screen);
    let (mut client, server) = UnixStream::pair().unwrap();
    let conn = tokio::spawn(serve_conn(hub.clone(), server));
    let request = Request::DecideTrust {
        run_id: run.id.clone(),
        request_id: request_id.clone(),
        allow: true,
    };
    let mut bytes = serde_json::to_vec(&request).unwrap();
    bytes.push(b'\n');
    client.write_all(&bytes).await.unwrap();
    // No deadline: a loaded machine can take seconds to start the fake, and a
    // decision that fails before the key press answers the client instead.
    let mut client = BufReader::new(client);
    let mut reply = String::new();
    tokio::select! {
        () = async {
            while std::fs::read_to_string(&calls).ok().as_deref() != Some("keys\n") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } => {}
        read = client.read_line(&mut reply) => panic!("answered before the key press: {read:?} {reply}"),
    }
    drop(client);
    // Shorter than the fixture's 60 s command deadline, so only the hang-up
    // can end the connection in time.
    tokio::time::timeout(Duration::from_secs(30), conn)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        hub.recorded_run(&run.id)
            .unwrap()
            .trust_decision
            .unwrap()
            .outcome,
        InputOutcome::DeliveryUnknown
    );
    hub.decide_trust(&run.id, &request_id, true).await.unwrap();
    assert_eq!(std::fs::read_to_string(calls).unwrap().lines().count(), 1);
}
