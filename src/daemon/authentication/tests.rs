use super::*;
use crate::daemon::test_support::{authentication_hub, hub};

#[test]
fn direct_launch_resolves_the_owning_projects_checkout_for_the_selected_host() {
    let dir = tempfile::tempdir().unwrap();
    let h = hub(dir.path());
    let (alpha, beta, bare) = {
        let mut store = h.store.lock().unwrap();
        let mut ids = Vec::new();
        for (name, checkouts) in [
            (
                "Alpha",
                vec![("local", "/alpha"), ("linux", "/remote/alpha")],
            ),
            ("Beta", vec![("local", "/beta"), ("linux", "/remote/beta")]),
            ("Bare", vec![]),
        ] {
            let project = store.create_project(name).unwrap();
            let map = checkouts
                .into_iter()
                .map(|(host, path)| (host.to_string(), path.to_string()))
                .collect();
            let default_host = (name == "Beta").then(|| "linux".to_string());
            store
                .configure_project(&project.id, default_host, map)
                .unwrap();
            ids.push(store.create_workstream(&project.id, "Work").unwrap().id);
        }
        (ids[0].clone(), ids[1].clone(), ids[2].clone())
    };
    let resolve = |ws: &str, cwd: &str, host: Option<&str>| {
        h.direct_launch(ws, cwd, Some("claude"), None, host, None)
    };
    let local = resolve(&alpha, "", None).unwrap();
    assert_eq!(
        (local.host.as_str(), local.cwd.as_str()),
        ("local", "/alpha")
    );
    let remote = resolve(&alpha, "  ", Some("linux")).unwrap();
    assert_eq!(remote.cwd, "/remote/alpha");
    let beta_local = resolve(&beta, "", Some("local")).unwrap();
    assert_eq!(beta_local.cwd, "/beta", "never Alpha's checkout");
    let inherited = resolve(&beta, "", None).unwrap();
    assert_eq!(
        (inherited.host.as_str(), inherited.cwd.as_str()),
        ("linux", "/remote/beta")
    );
    let explicit = resolve(&beta, "/owner/override", None).unwrap();
    assert_eq!(explicit.cwd, "/owner/override");
    for host in [None, Some("local"), Some("linux")] {
        let error = resolve(&bare, "", host).unwrap_err().to_string();
        assert!(
            error.contains("project checkout is missing for host"),
            "{error}"
        );
        assert!(
            !error.contains("/alpha") && !error.contains("/beta"),
            "{error}"
        );
    }
    assert!(resolve(&alpha, "", Some("elsewhere"))
        .unwrap_err()
        .to_string()
        .contains("missing for host elsewhere"));
}
fn direct_auth_request(workstream: &str, dir: &Path) -> Request {
    Request::LaunchRun {
        agent_kind: None,
        workstream_id: workstream.into(),
        cwd: dir.to_string_lossy().into(),
        cli: Some("claude".into()),
        prompt: None,
        host: Some(LOCAL_HOST.into()),
    }
}
#[tokio::test]
async fn accepted_source_receipt_precedes_removed_host_and_changed_context() {
    let dir = tempfile::tempdir().unwrap();
    let h = hub(dir.path());
    let (workstream, accepted) = {
        let mut store = h.store.lock().unwrap();
        let project = store.create_project("Accepted source").unwrap();
        let workstream = store
            .create_workstream(&project.id, "Original destination")
            .unwrap();
        let run = store
            .create_run(
                &workstream.id,
                "claude",
                "/original-checkout",
                "original-session",
            )
            .unwrap();
        (workstream.id, run.id)
    };
    let settings = h
        .direct_launch(
            &workstream,
            "/original-checkout",
            Some("claude"),
            Some("Frozen task"),
            Some("removed-host"),
            None,
        )
        .unwrap();
    let registration = crate::planning::MapSource {
        host: "removed-host".into(),
        checkout: "/original-checkout".into(),
        path: "map.md".into(),
        spoke_id: Some("original-spoke".into()),
        herdr_session: "original-session".into(),
    };
    let expected = crate::planning::SourcePreview {
        request: crate::planning::SourceRequest::Map {
            map_id: "removed-map".into(),
            ticket: 1,
        },
        options: Default::default(),
        source: crate::planning::RunSource::Map {
            map_id: "removed-map".into(),
            ticket: 1,
            ticket_path: "issues/01-owned.md".into(),
            revision: "original-revision".into(),
            source: registration.clone(),
            registration: Box::new(registration),
        },
        settings,
        execution_spoke_id: Some("original-spoke".into()),
        execution_session: Some("original-session".into()),
    };
    {
        let mut store = h.store.lock().unwrap();
        store
            .update_run(&accepted, |run| {
                run.host = "removed-host".into();
                run.status = RunStatus::Unknown;
                run.source_request_id = Some("accepted-source".into());
                run.source_preview = Some(expected.clone());
                run.source_stage = Some(crate::planning::SourceStage::Claimed);
                run.launch = Some(expected.settings.clone());
            })
            .unwrap();
        store.data.launch_defaults.cli = "opencode".into();
        store.save().unwrap();
    }
    assert!(h.herdr_for("removed-host").is_err());
    assert!(h.store.lock().unwrap().data.planning.maps.is_empty());
    let before = serde_json::to_value(&h.store.lock().unwrap().data).unwrap();
    for _ in 0..2 {
        match h
            .handle(Request::LaunchSource {
                request_id: "accepted-source".into(),
                expected: Box::new(expected.clone()),
            })
            .await
        {
            Response::Run { ok: true, run } => assert_eq!(run.id, accepted),
            other => panic!("accepted receipt was hidden by a fresh check: {other:?}"),
        }
    }
    match h
        .handle(Request::Wayfinder {
            map: "removed-map".into(),
            ticket: 1,
            request_id: "accepted-source".into(),
        })
        .await
    {
        Response::Run { ok: true, run } => assert_eq!(run.id, accepted),
        other => panic!("Wayfinder hid a canonical accepted receipt: {other:?}"),
    }
    assert!(matches!(
        h.handle(Request::Wayfinder {
            map: "removed-map".into(),
            ticket: 2,
            request_id: "accepted-source".into(),
        })
        .await,
        Response::Err { ok: false, .. }
    ));
    for changed in [
        crate::planning::SourcePreview {
            request: crate::planning::SourceRequest::Map {
                map_id: "another-map".into(),
                ticket: 1,
            },
            ..expected.clone()
        },
        crate::planning::SourcePreview {
            request: crate::planning::SourceRequest::Map {
                map_id: "removed-map".into(),
                ticket: 2,
            },
            ..expected.clone()
        },
        crate::planning::SourcePreview {
            execution_session: Some("different-session".into()),
            ..expected.clone()
        },
        crate::planning::SourcePreview {
            settings: crate::workflow::EffectiveLaunch {
                final_prompt: "Different task".into(),
                ..expected.settings.clone()
            },
            ..expected.clone()
        },
    ] {
        assert!(h
            .launch_source("accepted-source", &changed)
            .await
            .unwrap_err()
            .to_string()
            .contains("request ID belongs to another launch"));
    }
    assert!(h
        .launch_source("genuinely-new-source", &expected)
        .await
        .is_err());
    assert_eq!(
        serde_json::to_value(&h.store.lock().unwrap().data).unwrap(),
        before
    );
    assert!(
        h.source_launches.lock().unwrap().is_empty(),
        "accepted reads never entered a fresh host launch gate"
    );
    assert!(h.authentication_admissions.lock().unwrap().is_empty());
    assert!(h.authentication_confirmations.lock().unwrap().is_empty());
}
#[tokio::test]
async fn wayfinder_freezes_source_request_before_authentication_and_cannot_bypass_it() {
    let dir = tempfile::tempdir().unwrap();
    let (h, workstream, _) = authentication_hub(dir.path(), "unparseable owned status");
    std::fs::create_dir(dir.path().join("issues")).unwrap();
    std::fs::write(dir.path().join("map.md"), "# Owned auth map\n").unwrap();
    let ticket = dir.path().join("issues/01-owned.md");
    std::fs::write(
        &ticket,
        "# Owned ticket\nType: build\nStatus: open\n\n## Demo\nFixture only.\n",
    )
    .unwrap();
    let project = {
        let mut store = h.store.lock().unwrap();
        let id = store
            .data
            .workstreams
            .iter()
            .find(|ws| ws.id == workstream)
            .unwrap()
            .project_id
            .clone();
        store
            .data
            .projects
            .iter_mut()
            .find(|project| project.id == id)
            .unwrap()
            .checkouts
            .insert(LOCAL_HOST.into(), dir.path().to_string_lossy().into());
        store.save().unwrap();
        id
    };
    let map = h
        .register_map(None, &project, LOCAL_HOST, "map.md", Some(&workstream))
        .await
        .unwrap();
    let request_id = "owned-wayfinder-auth";
    let (id, preview) = match h
        .handle(Request::Wayfinder {
            map: map.id.clone(),
            ticket: 1,
            request_id: request_id.into(),
        })
        .await
    {
        Response::AuthenticationRequired {
            confirmation_id: Some(id),
            preview,
            ..
        } => (id, preview),
        other => {
            panic!("Wayfinder did not expose its source authentication challenge: {other:?}")
        }
    };
    let pending = {
        let all = h.authentication_confirmations.lock().unwrap();
        let pending = all.get(&id).unwrap();
        assert_eq!(pending.settings, preview);
        serde_json::from_value::<Request>(pending.request.clone()).unwrap()
    };
    match pending {
        Request::LaunchSource {
            request_id: stored_id,
            expected,
        } => {
            assert_eq!(stored_id, request_id);
            assert_eq!(expected.settings, preview);
            assert_eq!(
                expected.request,
                crate::planning::SourceRequest::Map {
                    map_id: map.id.clone(),
                    ticket: 1
                }
            );
        }
        other => panic!("confirmation stored an unfrozen command: {other:?}"),
    }
    assert!(h.store.lock().unwrap().data.runs.is_empty());
    assert!(!std::fs::read_to_string(&ticket)
        .unwrap()
        .contains("Drover claim:"));
    assert!(matches!(
        h.dispatch(
            Request::Wayfinder {
                map: map.id,
                ticket: 1,
                request_id: "alternate-wayfinder".into(),
            },
            None
        )
        .await,
        Response::Err { ok: false, .. }
    ));
    h.settings.lock().unwrap().document.revision += 1;
    assert!(matches!(
        h.handle(Request::ConfirmAuthentication {
            confirmation_id: id
        })
        .await,
        Response::AuthenticationResult { ok: false, .. }
    ));
    assert!(h.store.lock().unwrap().data.runs.is_empty());
    assert!(!std::fs::read_to_string(ticket)
        .unwrap()
        .contains("Drover claim:"));
    assert!(h.authentication_admissions.lock().unwrap().is_empty());
}
#[tokio::test]
async fn authentication_blocks_definitive_signed_out_preflight_across_launch_families() {
    let dir = tempfile::tempdir().unwrap();
    let (h, workstream, settings) =
        authentication_hub(dir.path(), r#"{"loggedIn":false,"authMethod":"none"}"#);
    let source = crate::planning::SourcePreview {
        request: crate::planning::SourceRequest::Document {
            attachment_id: "owned-doc".into(),
        },
        options: Default::default(),
        source: crate::planning::RunSource::Document {
            artifact_id: "owned-artifact".into(),
            attachment_id: "owned-doc".into(),
            attachment_revision: 0,
            reference: crate::planning::DocumentReference::Url {
                url: "https://example.invalid/owned".into(),
            },
        },
        settings: settings.clone(),
        execution_spoke_id: None,
        execution_session: Some("none".into()),
    };
    let continuation = crate::continuation::Preview {
        action: crate::continuation::Action::LaunchAgain,
        run_id: "not-yet-admitted".into(),
        settings: settings.clone(),
        target: h.herdr.target(),
        spoke_id: None,
        exited_ms: Some(1),
        native_session: None,
        method: "owned fixture".into(),
    };
    let requests = vec![
        direct_auth_request(&workstream, dir.path()),
        Request::LaunchWorkflow {
            request_id: "owned-workflow".into(),
            workstream_id: workstream.clone(),
            options: crate::workflow::LaunchOptions {
                workflow_id: String::new(),
                prompt: String::new(),
                ..Default::default()
            },
            expected: Box::new(settings.clone()),
        },
        Request::LaunchSource {
            request_id: "owned-source".into(),
            expected: Box::new(source),
        },
        Request::ContinueRun {
            request_id: "owned-continuation".into(),
            expected: Box::new(continuation),
        },
    ];
    for request in requests {
        match h.handle(request).await {
            Response::AuthenticationRequired {
                authentication,
                confirmation_id,
                ..
            } => {
                assert_eq!(authentication.status, crate::cli_auth::Status::SignedOut);
                assert!(
                    confirmation_id.is_none(),
                    "known signed-out has no bypass ID"
                );
            }
            other => panic!("unexpected response {other:?}"),
        }
    }
    assert!(h.store.lock().unwrap().data.runs.is_empty());
    assert!(h.authentication_confirmations.lock().unwrap().is_empty());
    assert!(h.authentication_admissions.lock().unwrap().is_empty());
    assert!(
        h.take_authentication_admission(&format!("direct:{workstream}"), &settings)
            .is_err(),
        "internal alternate entry point has no permit"
    );
}
#[test]
fn identical_launches_confirmed_together_each_keep_their_own_admission() {
    let observation = |id: &str| crate::cli_auth::Observation {
        status: crate::cli_auth::Status::SignedIn,
        cli: "claude".into(),
        host: "local".into(),
        target: HerdrTarget::tui("t"),
        context: "c".into(),
        context_id: id.into(),
        executable: Some("/bin/claude".into()),
        observed_ms: 1,
        method: "m".into(),
        reason: "r".into(),
        login_command: "l".into(),
        alternative: false,
        version: None,
    };
    let mut admissions = AuthenticationAdmissions::default();
    let a = admissions.grant("direct:w:1", observation("a"));
    let b = admissions.grant("direct:w:1", observation("b"));
    let other = admissions.grant("direct:w:2", observation("other"));
    assert_ne!(a, b);
    // Taken in reverse order: each consumes its own, never the first waiting.
    assert_eq!(admissions.take("direct:w:1", b).unwrap().context_id, "b");
    assert!(admissions.take("direct:w:1", b).is_none(), "one use each");
    assert!(admissions.take("direct:w:2", a).is_none(), "another key");
    assert_eq!(admissions.take("direct:w:1", a).unwrap().context_id, "a");
    assert!(admissions.take("direct:w:1", a).is_none());
    // A finished dispatch releases only what it was granted, and only if
    // nothing took it.
    let c = admissions.grant("direct:w:1", observation("c"));
    let d = admissions.grant("direct:w:1", observation("d"));
    admissions.release("direct:w:1", c);
    assert!(admissions.take("direct:w:1", c).is_none());
    assert_eq!(admissions.take("direct:w:1", d).unwrap().context_id, "d");
    admissions.release("direct:w:1", d);
    assert!(admissions.take("direct:w:1", d).is_none());
    assert!(admissions.take("direct:w:2", other).is_some());
    assert!(admissions.is_empty());
}
#[tokio::test]
async fn a_poisoned_admissions_mutex_does_not_panic_the_taker() {
    let dir = tempfile::tempdir().unwrap();
    let (h, workstream, settings) =
        authentication_hub(dir.path(), r#"{"loggedIn":true,"authMethod":"claude.ai"}"#);
    let scope = format!("direct:{workstream}");
    // Poison the mutex the way a panicking holder would.
    std::thread::scope(|threads| {
        let _ = threads
            .spawn(|| {
                let _held = h.authentication_admissions.lock().unwrap();
                panic!("poison the admissions mutex");
            })
            .join();
    });
    assert!(h.authentication_admissions.is_poisoned());
    // A task with no permit is refused with the usual error, not a panic.
    let error = ADMISSION_TOKEN
        .scope(1, async {
            h.take_authentication_admission(&scope, &settings)
        })
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("preview it first"),
        "{error:#}"
    );
}
#[tokio::test]
async fn overlapping_dispatches_each_consume_the_admission_granted_to_them() {
    let dir = tempfile::tempdir().unwrap();
    let (h, workstream, settings) =
        authentication_hub(dir.path(), r#"{"loggedIn":true,"authMethod":"claude.ai"}"#);
    let scope = format!("direct:{workstream}");
    let key = Hub::authentication_key(&scope, &settings);
    let executable = dir.path().join("claude");
    let observation = |id: &str| crate::cli_auth::Observation {
        status: crate::cli_auth::Status::SignedIn,
        cli: "claude".into(),
        host: LOCAL_HOST.into(),
        target: h.herdr.target(),
        context: "c".into(),
        context_id: id.into(),
        executable: Some(executable.to_string_lossy().into_owned()),
        observed_ms: crate::state::now_ms(),
        method: "m".into(),
        reason: "r".into(),
        login_command: "l".into(),
        alternative: false,
        version: None,
    };
    let (a, b) = {
        let mut admissions = h.authentication_admissions.lock().unwrap();
        (
            admissions.grant(&key, observation("a")),
            admissions.grant(&key, observation("b")),
        )
    };
    // The later grant dispatches first and takes its own, not waiting[0].
    ADMISSION_TOKEN
        .scope(b, async {
            h.take_authentication_admission(&scope, &settings)
        })
        .await
        .unwrap();
    {
        let admissions = h.authentication_admissions.lock().unwrap();
        let left = &admissions.waiting[&key];
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].0, a, "the first launch's admission is untouched");
    }
    // The token b already used cannot take a's admission.
    assert!(ADMISSION_TOKEN
        .scope(b, async {
            h.take_authentication_admission(&scope, &settings)
        })
        .await
        .is_err());
    ADMISSION_TOKEN
        .scope(a, async {
            h.take_authentication_admission(&scope, &settings)
        })
        .await
        .unwrap();
    assert!(h.authentication_admissions.lock().unwrap().is_empty());
}
#[test]
fn dropping_an_admission_guard_tolerates_a_poisoned_mutex() {
    let admissions = Mutex::new(AuthenticationAdmissions::default());
    let observation = crate::cli_auth::Observation {
        status: crate::cli_auth::Status::SignedIn,
        cli: "claude".into(),
        host: "local".into(),
        target: HerdrTarget::tui("t"),
        context: "c".into(),
        context_id: "a".into(),
        executable: Some("/bin/claude".into()),
        observed_ms: 1,
        method: "m".into(),
        reason: "r".into(),
        login_command: "l".into(),
        alternative: false,
        version: None,
    };
    let token = admissions.lock().unwrap().grant("k", observation);
    let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _held = admissions.lock().unwrap();
        panic!("poison the admissions mutex");
    }));
    assert!(poisoned.is_err() && admissions.is_poisoned());
    // Dropping the guard must neither panic nor leave the grant behind.
    drop(AuthenticationAdmissionGuard {
        admissions: &admissions,
        key: "k".into(),
        token,
    });
    assert!(admissions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_empty());
}
#[tokio::test]
async fn authentication_confirmation_is_one_use_and_checks_changed_preview() {
    let dir = tempfile::tempdir().unwrap();
    let (h, workstream, _) = authentication_hub(dir.path(), "unparseable owned fixture");
    let id = match h.handle(direct_auth_request(&workstream, dir.path())).await {
        Response::AuthenticationRequired {
            confirmation_id: Some(id),
            ..
        } => id,
        other => panic!("unexpected response {other:?}"),
    };
    h.store.lock().unwrap().data.launch_defaults.instructions = "changed after preview".into();
    let changed = serde_json::to_value(
        h.handle(Request::ConfirmAuthentication {
            confirmation_id: id,
        })
        .await,
    )
    .unwrap();
    assert_eq!(changed["ok"], false);
    assert!(h.store.lock().unwrap().data.runs.is_empty());
    let id = match h.handle(direct_auth_request(&workstream, dir.path())).await {
        Response::AuthenticationRequired {
            confirmation_id: Some(id),
            ..
        } => id,
        other => panic!("unexpected response {other:?}"),
    };
    let first = serde_json::to_value(
        h.handle(Request::ConfirmAuthentication {
            confirmation_id: id.clone(),
        })
        .await,
    )
    .unwrap();
    assert_eq!(first["ok"], true);
    let second = serde_json::to_value(
        h.handle(Request::ConfirmAuthentication {
            confirmation_id: id,
        })
        .await,
    )
    .unwrap();
    assert_eq!(first, second);
    assert_eq!(h.store.lock().unwrap().data.runs.len(), 1);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if h.store.lock().unwrap().data.runs[0].status == RunStatus::Failed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn doctor_operation_uses_captured_selection_even_if_changed_before_first_poll() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("unexpected-probe");
    let executable = dir.path().join("must-not-run");
    std::fs::write(
        &executable,
        format!(
            "#!/bin/sh\nprintf probe > '{}'; exit 93\n",
            marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut h = hub(dir.path());
    Arc::get_mut(&mut h).unwrap().herdr = HerdrClient::new(executable.to_str().unwrap(), "none")
        .with_path(dir.path().to_str().unwrap().into());
    let original: crate::herdr::HerdrTarget = serde_json::from_value(serde_json::json!({"backend":"core","session":"captured-unsupported","socket":null,"machine":null})).unwrap();
    h.store.lock().unwrap().data.local_herdr_target = Some(original.clone());
    let revision = h.settings.lock().unwrap().document.revision;
    let (target, checkouts) = h.diagnostic_inputs(LOCAL_HOST).unwrap();
    let operation = h.diagnostics(LOCAL_HOST, target, checkouts, revision);
    // An async operation has not been polled yet: reproduce the exact
    // capture-to-first-poll seam without clocks or scheduling assumptions.
    h.store.lock().unwrap().data.local_herdr_target = Some(h.herdr.target());
    let report = operation.await.unwrap();
    assert_eq!(report.checks.len(), 1);
    assert_eq!(report.checks[0].target.as_ref(), Some(&original));
    assert_eq!(report.checks[0].host, LOCAL_HOST);
    assert_eq!(report.checks[0].outcome, crate::doctor::Outcome::Fail);
    assert!(report.checks[0].detail.contains("unsupported"));
    assert!(
        !marker.exists(),
        "newer supported selection must not be probed"
    );
}

#[tokio::test]
async fn doctor_timeout_retains_request_start_target_after_stored_selection_changes() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("version-started");
    let executable = dir.path().join("owned-herdr");
    // Only this owned Herdr --version call waits. Refusal stubs keep
    // CLI version/auth lookups from falling through to installed alternatives.
    for cli in ["claude", "codex", "opencode"] {
        let stub = dir.path().join(cli);
        std::fs::write(&stub, "#!/bin/sh\nexit 93\n").unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(&executable, format!("#!/bin/sh\nif [ \"$1\" = --version ]; then printf started > '{}'; exec /bin/sleep 10; fi\nexit 93\n", marker.display())).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut h = hub(dir.path());
    Arc::get_mut(&mut h).unwrap().herdr = HerdrClient::new(executable.to_str().unwrap(), "none")
        .with_path(dir.path().to_str().unwrap().into());
    let original = h
        .store
        .lock()
        .unwrap()
        .data
        .local_herdr_target
        .clone()
        .unwrap();
    let running = {
        let h = h.clone();
        tokio::spawn(async move {
            // The probe must start before this runs out, so it is generous;
            // the probe itself sleeps far longer.
            h.diagnostics_with_timeout(LOCAL_HOST, Duration::from_secs(4))
                .await
                .unwrap()
        })
    };
    tokio::time::timeout(Duration::from_secs(30), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("owned version probe started under the original target");
    let replacement = crate::herdr::HerdrTarget::tui("replacement-after-request-start");
    h.store.lock().unwrap().data.local_herdr_target = Some(replacement.clone());
    let report = running.await.unwrap();
    assert_eq!(report.checks.len(), 1);
    let check = &report.checks[0];
    assert_eq!(check.host, LOCAL_HOST);
    assert_eq!(check.target.as_ref(), Some(&original));
    assert_eq!(
        check.context,
        "configured host route; request-start target snapshot"
    );
    assert!(check.method.contains("Existing configured host route"));
    assert!(check.detail.contains("timed out"));
    assert!(check.observed_ms > 0);
    assert_eq!(check.outcome, crate::doctor::Outcome::UnableToDetermine);
    assert!(!check.ok);
    assert_eq!(report.totals.unable_to_determine, 1);
    assert_eq!(
        h.store.lock().unwrap().data.local_herdr_target,
        Some(replacement)
    );
}

#[tokio::test]
async fn an_opencode_older_than_the_adapter_is_refused_before_launch() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (h, workstream, _) = authentication_hub(dir.path(), "unused");
    let opencode = dir.path().join("opencode");
    std::fs::write(
        &opencode,
        "#!/bin/sh\n[ \"$1\" = --version ] && echo 1.19.6\n",
    )
    .unwrap();
    std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut request = direct_auth_request(&workstream, dir.path());
    if let Request::LaunchRun { cli, .. } = &mut request {
        *cli = Some("opencode".into());
    }

    let reply = serde_json::to_value(h.handle(request).await).unwrap();

    assert_eq!(reply["ok"], false, "{reply}");
    assert!(reply.get("authentication").is_none(), "{reply}");
    let error = reply["error"].as_str().unwrap();
    assert!(
        error.contains("OpenCode 1.19.6") && error.contains("requires OpenCode 2.x"),
        "{error}"
    );
    assert!(h.store.lock().unwrap().data.runs.is_empty());
}
