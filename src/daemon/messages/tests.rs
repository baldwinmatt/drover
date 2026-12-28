use super::*;
use crate::daemon::test_support::PromptRig;

fn sender(rig: &PromptRig) -> String {
    let mut store = rig.hub.store.lock().unwrap();
    let workstream = store.data.workstreams[0].id.clone();
    store
        .create_run(&workstream, "codex", "/tmp", "none")
        .unwrap()
        .id
}

#[tokio::test]
async fn a_message_waits_for_an_idle_recipient_and_is_typed_once() {
    let rig = PromptRig::new("working");
    let from = sender(&rig);
    rig.hub
        .send_message(&from, &rig.run, "m1", "rebase first")
        .await
        .unwrap();
    rig.hub.deliver_owner_prompts().await;
    assert!(rig.sends().is_empty());

    rig.status("idle");
    rig.hub.deliver_owner_prompts().await;
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.sends().len(), 1);
    let typed = std::fs::read_to_string(rig.dir.path().join("argv")).unwrap();
    assert!(typed.contains("> rebase first"), "{typed}");
}

#[tokio::test]
async fn an_uncertain_message_is_never_resent_and_blocks_further_input() {
    let rig = PromptRig::new("idle");
    let from = sender(&rig);
    rig.fail_sends();
    rig.hub
        .send_message(&from, &rig.run, "m1", "hello")
        .await
        .unwrap();
    rig.hub.deliver_owner_prompts().await;
    rig.settle();
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.sends().len(), 1);

    let retry = rig
        .hub
        .send_message(&from, &rig.run, "m1", "hello")
        .await
        .unwrap();
    assert_eq!(retry.state, Some(DeliveryState::Unknown));
    assert!(rig
        .hub
        .store
        .lock()
        .unwrap()
        .data
        .unresolved_prompt(&rig.run));
    assert!(rig
        .hub
        .send_message(&from, &rig.run, "m2", "again")
        .await
        .is_err());
    assert!(rig.send("owner-1", "carry on").await.is_err());
    assert_eq!(rig.sends().len(), 1);
}
