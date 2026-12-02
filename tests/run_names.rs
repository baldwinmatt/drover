//! Durable naming behavior through public state operations and on-disk migration.
use drover::state::{AgentKind, Store};

#[test]
fn kind_sequences_names_and_identity_survive_restart_and_removal() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("state.json");
    let mut s = Store::open(&path).unwrap();
    let p = s.create_project("Names").unwrap();
    let w = s.create_workstream(&p.id, "Work").unwrap();
    let a = s
        .create_named_run_on("local", &w.id, "codex", "/tmp", "demo", AgentKind::Review)
        .unwrap();
    let b = s
        .create_named_run_on("local", &w.id, "claude", "/tmp", "demo", AgentKind::Review)
        .unwrap();
    assert_eq!(a.display_name(), "Review 1");
    assert_eq!(b.display_name(), "Review 2");
    let custom = s
        .name_run(&a.id, AgentKind::Review, Some("  Security audit  "))
        .unwrap();
    assert_eq!(custom.display_name(), "Security audit");
    let changed = s.name_run(&a.id, AgentKind::Design, None).unwrap();
    assert_eq!(changed.kind_number, 1);
    assert_eq!(changed.display_name(), "Security audit");
    assert_eq!(
        (
            &changed.id,
            &changed.cwd,
            &changed.herdr_session,
            &changed.cli
        ),
        (&a.id, &a.cwd, &a.herdr_session, &a.cli)
    );
    assert_eq!(
        s.name_run(&a.id, AgentKind::Design, Some(""))
            .unwrap()
            .display_name(),
        "Design 1"
    );
    assert!(s
        .name_run(&a.id, AgentKind::Design, Some(&"x".repeat(201)))
        .is_err());
    drop(s);
    // Simulate a later lifecycle deletion: the high-water counter remains durable.
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    json["runs"]
        .as_array_mut()
        .unwrap()
        .retain(|r| r["id"] != b.id);
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    let mut s = Store::open(&path).unwrap();
    assert_eq!(s.data.runs[0].display_name(), "Design 1");
    let c = s
        .create_named_run_on("local", &w.id, "codex", "/tmp", "demo", AgentKind::Review)
        .unwrap();
    assert_eq!(c.display_name(), "Review 3");
    let back = s.name_run(&a.id, AgentKind::Review, None).unwrap();
    assert_eq!(back.display_name(), "Review 4");
    assert_eq!(
        s.name_run(&a.id, AgentKind::Review, None)
            .unwrap()
            .kind_number,
        4
    );
}

#[test]
fn legacy_migration_orders_by_creation_then_identity_and_persists_once() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("state.json");
    let mut s = Store::open(&path).unwrap();
    let p = s.create_project("Legacy").unwrap();
    let w = s.create_workstream(&p.id, "Work").unwrap();
    for _ in 0..3 {
        s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    }
    drop(s);
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    json.as_object_mut().unwrap().remove("run_kind_counters");
    for (i, r) in json["runs"].as_array_mut().unwrap().iter_mut().enumerate() {
        let r = r.as_object_mut().unwrap();
        r.remove("agent_kind");
        r.remove("kind_number");
        r.remove("custom_name");
        r.insert("created_ms".into(), (if i == 0 { 10 } else { 5 }).into());
        r.insert("id".into(), ["run_z", "run_b", "run_a"][i].into());
    }
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    let s = Store::open(&path).unwrap();
    let names: Vec<_> = s
        .data
        .runs
        .iter()
        .map(|r| (r.id.clone(), r.display_name()))
        .collect();
    assert_eq!(
        names,
        vec![
            ("run_z".into(), "Agent 3".into()),
            ("run_b".into(), "Agent 2".into()),
            ("run_a".into(), "Agent 1".into())
        ]
    );
    drop(s);
    let bytes = std::fs::read(&path).unwrap();
    let s = Store::open(&path).unwrap();
    assert_eq!(
        s.data
            .runs
            .iter()
            .map(|r| (r.id.clone(), r.display_name()))
            .collect::<Vec<_>>(),
        names
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn failed_name_save_rolls_back_name_and_counter() {
    let d = tempfile::tempdir().unwrap();
    let parent = d.path().join("state");
    std::fs::create_dir(&parent).unwrap();
    let mut s = Store::open(parent.join("state.json")).unwrap();
    let p = s.create_project("Rollback").unwrap();
    let w = s.create_workstream(&p.id, "Work").unwrap();
    let run = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    let old = s.data.clone();
    std::fs::rename(&parent, d.path().join("saved")).unwrap();
    std::fs::write(&parent, "blocks state directory").unwrap();
    assert!(s
        .name_run(&run.id, AgentKind::Research, Some("New name"))
        .is_err());
    assert_eq!(s.data, old);
}
