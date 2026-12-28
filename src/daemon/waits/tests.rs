use super::*;
use crate::daemon::test_support::PromptRig;

#[tokio::test]
async fn a_passed_deadline_is_typed_into_the_idle_waiter_once() {
    let rig = PromptRig::new("working");
    rig.hub
        .register_wait(&rig.run, WaitKind::Deadline, None, Some(60), None)
        .await
        .unwrap();
    rig.hub.store.lock().unwrap().data.waits[0].deadline_ms = 0;
    rig.hub.deliver_owner_prompts().await;
    assert!(rig.sends().is_empty());

    rig.status("idle");
    rig.hub.deliver_owner_prompts().await;
    rig.hub.deliver_owner_prompts().await;
    assert_eq!(rig.sends().len(), 1);
    let typed = std::fs::read_to_string(rig.dir.path().join("argv")).unwrap();
    assert!(typed.contains("the deadline passed"), "{typed}");
}
