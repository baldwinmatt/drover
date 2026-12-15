use super::*;
use crate::daemon::test_support::hub;

#[test]
fn an_old_spoke_and_an_offline_host_give_actionable_markview_errors() {
    let old = Hub::remote_markview_error(
        "linux",
        crate::herdr::HerdrError {
            kind: "spoke_unsupported".into(),
            message: "host does not recognize `markview_open` (build x)".into(),
        },
    )
    .to_string();
    assert!(old.contains("markview_open") && old.contains("Upgrade Drover on host linux"));
    let offline = Hub::remote_markview_error(
        "linux",
        crate::herdr::HerdrError {
            kind: "host_unreachable".into(),
            message: "connection refused".into(),
        },
    )
    .to_string();
    assert!(offline.contains("not reachable") && offline.contains("not changed"));
}

#[tokio::test]
async fn shared_checkout_artifact_does_not_associate_across_projects() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let folder = dir.path().join(".scratch/effort");
    std::fs::create_dir_all(folder.join("issues")).unwrap();
    let relative = ".scratch/effort/map.md";
    let path = dir.path().join(relative);
    std::fs::write(&path, "# Map\n").unwrap();
    let path = path.canonicalize().unwrap();
    let canonical = dir.path().canonicalize().unwrap();
    let checkout = canonical.to_str().unwrap();
    let (owner, other, artifact) = {
        let mut store = hub.store.lock().unwrap();
        let owner = store.create_project("Owner").unwrap();
        let other = store.create_project("Other").unwrap();
        for project in [&owner, &other] {
            store
                .configure_project(
                    &project.id,
                    Some(LOCAL_HOST.into()),
                    [(LOCAL_HOST.into(), checkout.into())].into(),
                )
                .unwrap();
        }
        let artifact = store
            .attach_artifact(
                crate::artifacts::AttachmentScope::Project(other.id.clone()),
                Some(crate::artifacts::ArtifactReference::File {
                    host: LOCAL_HOST.into(),
                    path: path.to_string_lossy().into(),
                }),
                None,
                None,
                "Map",
            )
            .unwrap();
        (owner.id, other.id, artifact.id)
    };
    hub.register_map(None, &owner, LOCAL_HOST, relative, None)
        .await
        .unwrap();
    let Response::Artifacts {
        map_associations, ..
    } = hub.artifact_response()
    else {
        panic!("missing artifact response");
    };
    let associated = map_associations.get(&artifact).and_then(|m| m.get(&other));
    let registration = hub
        .register_artifact_map(&artifact, &other, checkout, relative)
        .await;
    assert!(
        associated.is_none()
            && matches!(&registration, Err(error) if error.to_string().contains("already registered")),
        "cross-project association {associated:?}, registration {registration:?}"
    );
}

#[tokio::test]
async fn artifact_map_associations_require_current_checkout_session_and_valid_source_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let h = hub(dir.path());
    let folder = dir.path().join(".scratch/effort");
    std::fs::create_dir_all(folder.join("issues")).unwrap();
    let path = folder.join("map.md");
    std::fs::write(&path, "# A map\n").unwrap();
    let (project, artifact) = {
        let mut s = h.store.lock().unwrap();
        let p = s.create_project("P").unwrap();
        s.data
            .projects
            .iter_mut()
            .find(|x| x.id == p.id)
            .unwrap()
            .checkouts
            .insert(LOCAL_HOST.into(), dir.path().to_string_lossy().into());
        let a = s
            .attach_artifact(
                crate::artifacts::AttachmentScope::Project(p.id.clone()),
                Some(crate::artifacts::ArtifactReference::File {
                    host: LOCAL_HOST.into(),
                    path: path.to_string_lossy().into(),
                }),
                None,
                None,
                "Map",
            )
            .unwrap();
        (p.id, a.id)
    };
    let map = h
        .register_map(None, &project, LOCAL_HOST, ".scratch/effort/map.md", None)
        .await
        .unwrap();
    let second = dir.path().join(".scratch/other");
    std::fs::create_dir_all(second.join("issues")).unwrap();
    std::fs::write(second.join("map.md"), "# Second map\n").unwrap();
    let other = h
        .register_map(None, &project, LOCAL_HOST, ".scratch/other/map.md", None)
        .await
        .unwrap();
    let other_path = other.location_binding.unwrap();
    let association = || {
        let Response::Artifacts {
            map_associations, ..
        } = h.artifact_response()
        else {
            panic!("wrong response")
        };
        map_associations
            .get(&artifact)
            .and_then(|m| m.get(&project))
            .cloned()
    };
    assert_eq!(association(), Some(map.id.clone()));
    let mutate = |edit: &dyn Fn(&mut crate::planning::TrackedMap)| {
        let mut store = h.store.lock().unwrap();
        let record = store
            .data
            .planning
            .maps
            .iter_mut()
            .find(|r| r.id == map.id)
            .unwrap();
        *record = map.clone();
        edit(record);
    };
    mutate(&|record| record.location_binding = Some(other_path.clone()));
    assert_eq!(association(), None, "different canonical source binding");
    mutate(&|record| record.snapshot.as_mut().unwrap().location = other_path.clone());
    assert_eq!(association(), None, "snapshot from a different file");
    mutate(&|record| record.snapshot = None);
    assert_eq!(association(), None, "missing snapshot");
    mutate(&|_| {});
    {
        let mut s = h.store.lock().unwrap();
        s.data
            .projects
            .iter_mut()
            .find(|x| x.id == project)
            .unwrap()
            .checkouts
            .insert(LOCAL_HOST.into(), "/another-checkout".into());
    }
    assert_eq!(association(), None);
    {
        let mut s = h.store.lock().unwrap();
        s.data
            .projects
            .iter_mut()
            .find(|x| x.id == project)
            .unwrap()
            .checkouts
            .insert(LOCAL_HOST.into(), dir.path().to_string_lossy().into());
        s.data
            .planning
            .maps
            .iter_mut()
            .find(|m| m.id == map.id)
            .unwrap()
            .source
            .herdr_session = "another-session".into();
    }
    assert_eq!(association(), None);
    {
        let mut s = h.store.lock().unwrap();
        let m = s
            .data
            .planning
            .maps
            .iter_mut()
            .find(|m| m.id == map.id)
            .unwrap();
        m.source.herdr_session = "none".into();
        m.unavailable = Some("source could not be validated".into());
    }
    assert_eq!(association(), None);
}
