use super::*;
use crate::daemon::test_support::hub;

#[tokio::test]
async fn an_accepted_source_launch_is_replayed_even_when_the_host_target_is_unverified() {
    // F2b #16: replay precedes the strict Herdr target check.
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let preview = {
        let mut store = hub.store.lock().unwrap();
        let project = store.create_project("Replay").unwrap();
        let workstream = store.create_workstream(&project.id, "Runs").unwrap();
        let settings = crate::workflow::EffectiveLaunch {
            agent_kind: crate::state::AgentKind::None,
            workstream_id: workstream.id.clone(),
            workflow_id: "wf".into(),
            workflow_revision: 1,
            workflow_name: "Frozen".into(),
            host: "local".into(),
            cwd: "/tmp".into(),
            cli: "claude".into(),
            model: None,
            instructions: String::new(),
            prompt: String::new(),
            final_prompt: String::new(),
        };
        let source = crate::planning::MapSource {
            host: "local".into(),
            checkout: "/c".into(),
            path: ".scratch/m".into(),
            spoke_id: None,
            herdr_session: "none".into(),
        };
        let preview = crate::planning::SourcePreview {
            request: crate::planning::SourceRequest::Document {
                attachment_id: "a".into(),
            },
            options: Default::default(),
            source: crate::planning::RunSource::Map {
                map_id: "m".into(),
                ticket: 1,
                ticket_path: "1.md".into(),
                revision: "r".into(),
                source: source.clone(),
                registration: Box::new(source),
            },
            settings,
            execution_spoke_id: None,
            execution_session: Some("none".into()),
        };
        let run = store
            .create_run(&workstream.id, "claude", "/tmp", "none")
            .unwrap();
        let preview_for_run = preview.clone();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Unknown;
                r.source_request_id = Some("replay-1".into());
                r.source_preview = Some(preview_for_run);
            })
            .unwrap();
        store.data.local_herdr_target = None;
        preview
    };
    let run = hub.launch_source("replay-1", &preview).await.unwrap();
    assert_eq!(run.source_request_id.as_deref(), Some("replay-1"));
    // A genuinely new request still needs a verified target.
    let error = hub.launch_source("replay-2", &preview).await.unwrap_err();
    assert!(error.to_string().contains("Herdr target"), "{error:#}");
}

#[test]
fn only_permanent_release_errors_may_be_abandoned() {
    let error = |kind: &str, message: &str| HerdrError {
        kind: kind.into(),
        message: message.into(),
    };
    for permanent in [
        error(
            "identity_mismatch",
            "the run no longer belongs to this spoke",
        ),
        error("remote_mcp", "unknown host linux"),
        error("remote_mcp", "project checkout is unavailable"),
        error("remote_mcp", "map source is unavailable"),
    ] {
        assert!(release_error_is_permanent(&permanent), "{permanent:?}");
    }
    for transient in [
        error("link_lost", "link lost"),
        error("timeout", "no reply"),
        error("host_unreachable", "ssh: connection refused"),
        error("ambiguous", "unclear"),
        error("remote_mcp", "previous map read is still in progress"),
    ] {
        assert!(!release_error_is_permanent(&transient), "{transient:?}");
    }
}

#[test]
fn a_successful_release_clears_the_stale_retained_claim_diagnostic() {
    // F2b #15.
    let failed = format!("Ticket claim refused; nothing launched: x{RELEASE_DIAGNOSTIC}link lost");
    assert_eq!(
        without_release_diagnostic(&failed),
        "Ticket claim refused; nothing launched: x"
    );
    assert_eq!(
        without_release_diagnostic(
            "Ticket claim outcome unknown; nothing launched; reconciling own claim: y"
        ),
        "Ticket claim outcome unknown; nothing launched: y"
    );
}
