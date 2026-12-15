use crate::daemon::test_support::hub;

#[tokio::test]
async fn settings_host_edits_replace_routes_without_rewriting_recorded_run_identity() {
    let dir = tempfile::tempdir().unwrap();
    let h = hub(dir.path());
    let run = {
        let mut store = h.store.lock().unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        store.upsert_host("linux", "old-host").unwrap();
        store.set_host_pin("linux", Some("recorded-spoke")).unwrap();
        store.data.hosts[0].herdr_target = Some(crate::herdr::HerdrTarget::tui("remote"));
        store
            .create_run_on("linux", &w.id, "claude", "/tmp", "remote")
            .unwrap()
    };
    let mut config = crate::settings::Config::default();
    config.hosts.insert(
        "linux".into(),
        crate::settings::Host {
            target: "old-host".into(),
            herdr_target: Some(crate::herdr::HerdrTarget::tui("remote")),
        },
    );
    h.save_settings(0, config.clone()).await.unwrap();
    let old = h.remotes.lock().unwrap()["linux"].clone();
    let before = h.recorded_run(&run.id).unwrap();
    config.hosts.get_mut("linux").unwrap().target = "new-host".into();
    config.hosts.get_mut("linux").unwrap().herdr_target =
        Some(crate::herdr::HerdrTarget::tui("changed"));
    config.defaults.agent_kind = crate::state::AgentKind::Design;
    h.save_settings(1, config.clone()).await.unwrap();
    assert_eq!(h.recorded_run(&run.id).unwrap(), before);
    assert!(
        h.endpoint_for_run(&run).is_err(),
        "changed configured target refuses old run control"
    );
    assert!(!old.ping().await, "retired links cannot reconnect");
    assert_eq!(h.store.lock().unwrap().data.hosts[0].target, "new-host");
    assert_eq!(
        h.store.lock().unwrap().data.launch_defaults.agent_kind,
        crate::state::AgentKind::Design
    );
    config.hosts.clear();
    h.save_settings(2, config).await.unwrap();
    assert!(
        h.herdr_for("linux").is_err(),
        "removed hosts have no route fallback"
    );
    assert_eq!(
        h.recorded_run(&run.id).unwrap().spoke_id.as_deref(),
        Some("recorded-spoke")
    );
    let mut bad = crate::settings::Config::default();
    bad.project_auto_close.insert("deleted".into(), true);
    assert!(
        h.save_settings(3, bad).await.is_err(),
        "cannot create preferences for absent scopes"
    );
}
