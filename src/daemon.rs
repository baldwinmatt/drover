//! Hub daemon: owns `state.json` and the Herdr observer, and serves a
//! line-delimited JSON protocol on a Unix socket (mode 0600).

use crate::herdr::NewTab;
use crate::herdr::{is_trust_dialog, trust_keys, HerdrClient, HerdrError, HerdrTarget, Pane};
use crate::host::{Herdr, HostState, Link};
use crate::spoke::{tab_from, Outcome};
use crate::state::DeliveryState;
use crate::state::FIRST_PROMPT_TIMEOUT;
use crate::state::LOCAL_HOST;
use crate::state::{InputOutcome, QuestionStatus, Run, RunStatus, Store};
use crate::verify::{matching_instance, unchecked, verify, Verification};
use anyhow::{Context, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

mod protocol;
pub use protocol::{
    HostView, McpSetup, Request, Response, RunView, StaleKind, StaleNotice, UnknownWorkstream,
};

mod archive;
use archive::TerminalAbsence;

mod artifacts;

mod authentication;
use authentication::{
    AuthenticationAdmissionGuard, AuthenticationAdmissions, AuthenticationConfirmation,
    ADMISSION_TOKEN,
};

mod auto_close;

mod continuation;
use continuation::{continuation_label, recorded_continuation_label, resume_request};
mod controls;

mod github_watch;

mod hosts;
use hosts::{affected_by_outage, tracks_local_pane, HOST_POLL};

mod labels;
use labels::{cli_label, launch_tab_label, recorded_launch_tab_label};

mod launch;
use launch::LaunchSelection;

mod maps;
use maps::{run_map_archived, MapObservationLocks, SourceSweep};

mod prompts;

mod questions;

mod runs;
use runs::claim_attention;

mod settings;

mod trust;
use trust::{local_trust_keys, trust_id};

mod runtime;
use runtime::configured_link;
#[cfg(test)]
use runtime::monitor;
pub use runtime::run_configured;

mod socket;
#[cfg(test)]
use socket::serve_conn;
pub use socket::{bind, bind_spoke, call, lock_state_directory, BoundSocket};

type PaneSnapshot = Result<Vec<Pane>, HerdrError>;

struct Hub {
    authentication: crate::cli_auth::Cache,
    authentication_admissions: Mutex<AuthenticationAdmissions>,
    authentication_confirmations: Mutex<HashMap<String, AuthenticationConfirmation>>,
    store: Arc<Mutex<Store>>,
    client_versions: Mutex<crate::run_controls::VersionRegistry>,
    /// Runtime-only minimum grace: wall-clock corrections cannot cause early input.
    auto_close_graces: Mutex<HashMap<String, (u64, tokio::time::Instant)>>,
    herdr: HerdrClient,
    remotes: Mutex<BTreeMap<String, Arc<Link>>>,
    settings: Mutex<crate::settings::Settings>,
    mcp: McpSetup,
    /// Woken whenever an owner saves an answer.
    answered: tokio::sync::Notify,
    interactions: tokio::sync::Mutex<()>,
    /// Serialises every Herdr workspace lookup, create and rebind.
    workspace_lock: tokio::sync::Mutex<()>,
    host_observations: Mutex<Weak<tokio::sync::OnceCell<PaneSnapshot>>>,
    host_snapshot: Mutex<Option<PaneSnapshot>>,
    github_observations: tokio::sync::Mutex<()>,
    github_session: Arc<Mutex<crate::github::Session>>,
    /// In-memory throttles: last add-time check per repository, last manual refresh.
    github_checked: Mutex<HashMap<String, std::time::Instant>>,
    github_pressed: Mutex<Option<std::time::Instant>>,
    reconcile_retries: Mutex<HashMap<String, (tokio::time::Instant, Duration)>>,
    absences: crate::run_controls::AbsenceTracker,
    source_launches: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    source_observations: MapObservationLocks,
    local_map_reads: Arc<Mutex<HashSet<String>>>,
    active_waits: Mutex<HashMap<String, usize>>,
    resuming_prompts: Mutex<HashSet<String>>,
    /// Questions whose failed wake claim has been logged in this process.
    wake_claim_failures_logged: Mutex<HashSet<String>>,
    history_reader: Arc<tokio::sync::Mutex<crate::history::Reader>>,
}

/// A session name no run records, for an endpoint that cannot be resolved.
const UNRESOLVED_SESSION: &str = "\u{0}unresolved-endpoint";

#[cfg(test)]
thread_local! {
    /// Test seam for `Hub::control_capability`; see there.
    static ENABLE_UNPROVEN_CONTROLS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Hub {
    /// Authentication admission precedes every mutation launch family. Durable
    /// receipts are resolved by dispatch before any new probe or confirmation.
    async fn handle(self: &Arc<Self>, req: Request) -> Response {
        let error = |e: anyhow::Error| Response::Err {
            ok: false,
            error: e.to_string(),
        };
        let req = match req {
            Request::Wayfinder {
                map,
                ticket,
                request_id,
            } => {
                if let Err(e) = crate::planning::valid_id(&request_id) {
                    return error(e);
                }
                // Canonical accepted IDs reconcile before today's registry,
                // source, endpoint or authentication can hide their receipt.
                let accepted = self
                    .store
                    .lock()
                    .unwrap()
                    .accepted_wayfinder(&request_id, &map, ticket)
                    .map(|run| run.cloned());
                match accepted {
                    Ok(Some(run)) => return Response::Run { ok: true, run },
                    Err(e) => return error(e),
                    Ok(None) => {}
                }
                let expected = match self.wayfinder_preview(&map, ticket).await {
                    Ok(preview) => preview,
                    Err(e) => return error(e),
                };
                // Store this exact source request in the existing one-use
                // confirmation, never rerun a selector or rebuild it on consent.
                Request::LaunchSource {
                    request_id,
                    expected: Box::new(expected),
                }
            }
            other => other,
        };
        if let Request::ConfirmAuthentication { confirmation_id } = req {
            let pending = {
                let mut all = self.authentication_confirmations.lock().unwrap();
                let Some(value) = all.get_mut(&confirmation_id) else {
                    return error(anyhow::anyhow!(
                        "Authentication confirmation expired; preview the launch again"
                    ));
                };
                if let Some(result) = &value.result {
                    return Response::AuthenticationResult {
                        ok: result["ok"] == true,
                        result: result.clone(),
                    };
                }
                if value.in_flight {
                    return error(anyhow::anyhow!("Launch confirmation is in progress; reconcile its accepted request, never resend"));
                }
                if value.created.elapsed() >= Duration::from_secs(240) {
                    return error(anyhow::anyhow!(
                        "Authentication confirmation expired; preview the launch again"
                    ));
                }
                value.in_flight = true;
                (
                    value.request.clone(),
                    value.observation.clone(),
                    value.settings.clone(),
                    value.configuration_revision,
                )
            };
            let original: Request = match serde_json::from_value(pending.0) {
                Ok(v) => v,
                Err(_) => return error(anyhow::anyhow!("Invalid stored launch preview")),
            };
            let settings = match self.authentication_launch(&original) {
                Ok(Some(v)) => v,
                Ok(None) => {
                    let result = Box::pin(self.dispatch(original, Some(pending.2))).await;
                    return self.finish_authentication(&confirmation_id, result);
                }
                Err(e) => return self.finish_authentication(&confirmation_id, error(e)),
            };
            let observed = match self
                .authentication_observation(&settings, Some(&original), false)
                .await
            {
                Ok(v) => v,
                Err(e) => return self.finish_authentication(&confirmation_id, error(e)),
            };
            if self.settings.lock().unwrap().document.revision != pending.3
                || settings != pending.2
                || observed.context_id != pending.1.context_id
                || observed.executable != pending.1.executable
                || observed.target != pending.1.target
                || !observed.fresh(crate::state::now_ms())
                || observed.blocks()
            {
                return self.finish_authentication(&confirmation_id,error(anyhow::anyhow!("Authentication or execution context changed; preview and check again. Nothing launched")));
            }
            let Some(scope) = Self::authentication_scope(&original) else {
                return self.finish_authentication(
                    &confirmation_id,
                    error(anyhow::anyhow!("Invalid launch admission scope")),
                );
            };
            let key = Self::authentication_key(&scope, &settings);
            let token = self
                .authentication_admissions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .grant(&key, observed);
            let _admission = AuthenticationAdmissionGuard {
                admissions: &self.authentication_admissions,
                key,
                token,
            };
            let result = ADMISSION_TOKEN
                .scope(token, Box::pin(self.dispatch(original, Some(pending.2))))
                .await;
            return self.finish_authentication(&confirmation_id, result);
        }
        if let Request::AuthenticationConfirmationStatus { confirmation_id } = req {
            let values = self.authentication_confirmations.lock().unwrap();
            return match values.get(&confirmation_id){Some(v)=>Response::AuthenticationConfirmationStatus{ok:true,authentication:v.observation.clone(),preview:v.settings.clone(),remaining_seconds:Duration::from_secs(240).saturating_sub(v.created.elapsed()).as_secs(),operation:serde_json::from_value::<Request>(v.request.clone()).map(|req|Self::authentication_operation(&req).to_owned()).unwrap_or_else(|_|"Launch preview unavailable".into()),result:v.result.clone(),in_flight:v.in_flight},None=>error(anyhow::anyhow!("Confirmation no longer exists in this hub. Inspect the Runs view and original accepted request; nothing will be repeated"))};
        }
        let settings = match self.authentication_launch(&req) {
            Ok(v) => v,
            Err(e) => return error(e),
        };
        if let Some(settings) = settings {
            let configuration_revision = self.settings.lock().unwrap().document.revision;
            let observation = match self
                .authentication_observation(&settings, Some(&req), false)
                .await
            {
                Ok(v) => v,
                Err(e) => return error(e),
            };
            if self.settings.lock().unwrap().document.revision != configuration_revision {
                return error(anyhow::anyhow!("Execution configuration changed while checking authentication; preview again. Nothing launched"));
            }
            if observation.blocks() || observation.executable.is_none() {
                return Response::AuthenticationRequired {
                    ok: false,
                    error: observation.reason.clone(),
                    authentication: observation,
                    preview: settings,
                    operation: Self::authentication_operation(&req).into(),
                    confirmation_id: None,
                };
            }
            // A CLI-owned observation cannot establish the environment of an
            // independently running Herdr pane. Do not silently claim parity.
            let id = crate::random_hex(16);
            let mut confirmations = self.authentication_confirmations.lock().unwrap();
            confirmations.retain(|_, v| v.created.elapsed() < Duration::from_secs(240));
            if confirmations.len() >= 128 {
                return error(anyhow::anyhow!(
                    "Too many pending authentication previews; cancel or wait for expiry"
                ));
            }
            confirmations.insert(
                id.clone(),
                AuthenticationConfirmation {
                    request: serde_json::to_value(&req).unwrap(),
                    observation: observation.clone(),
                    settings: settings.clone(),
                    configuration_revision,
                    created: tokio::time::Instant::now(),
                    in_flight: false,
                    result: None,
                },
            );
            return Response::AuthenticationRequired{ok:false,error:format!("{}. The native pane execution environment is not verified against this CLI-owned probe. Review this exact launch and explicitly choose Launch anyway",observation.reason),authentication:observation,preview:settings,operation:Self::authentication_operation(&req).into(),confirmation_id:Some(id)};
        }
        // The composed dispatch state machine is large in debug builds.
        // Keep it out of the enclosing request future's inline storage.
        Box::pin(self.dispatch(req, None)).await
    }

    async fn dispatch(
        self: &Arc<Self>,
        req: Request,
        authenticated_settings: Option<crate::workflow::EffectiveLaunch>,
    ) -> Response {
        let err = |e: anyhow::Error| Response::Err {
            ok: false,
            error: e.to_string(),
        };
        let reporting_run = match &req {
            Request::ReportStatus { run_id, .. }
            | Request::AskQuestion { run_id, .. }
            | Request::AskQuestionBatch { run_id, .. }
            | Request::GetQuestionBatch { run_id, .. }
            | Request::WaitAnswer { run_id, .. }
            | Request::AckDelivery { run_id, .. }
            | Request::ReportArtifact { run_id, .. }
            | Request::ReportPush { run_id, .. } => Some(run_id),
            _ => None,
        };
        if let Some(id) = reporting_run {
            if self.recorded_run(id).is_ok_and(|r| {
                r.continuations
                    .last()
                    .is_some_and(|a| a.preview.action == crate::continuation::Action::Resume)
                    && r.exited_ms.is_none()
                    && r.status != RunStatus::Running
            }) {
                return err(anyhow::anyhow!("Native resume identity is not yet verified; prior questions and reports remain private"));
            }
        }
        match req {
            Request::ConfirmAuthentication { .. }
            | Request::AuthenticationConfirmationStatus { .. } => err(anyhow::anyhow!(
                "Authentication confirmation cannot be nested"
            )),
            Request::AuthenticationStatus { host_id, force } => {
                match self.authentication_status(&host_id, force).await {
                    Ok(authentication) => Response::AuthenticationStatus {
                        ok: true,
                        authentication,
                    },
                    Err(e) => err(e),
                }
            }
            Request::Diagnostics { host_id } => match self
                .diagnostics_with_timeout(&host_id, Duration::from_secs(30))
                .await
            {
                Ok(diagnostics) => Response::Diagnostics {
                    ok: true,
                    diagnostics,
                },
                Err(error) => err(error),
            },
            Request::Continuations { run_id } => {
                let observed = self.recorded_run(&run_id);
                match observed {
                    Ok(run) => {
                        let panes = self.host_panes(&run.host).await;
                        let run = match self.record_run_observation(&run, &panes) {
                            Ok(run) => run,
                            Err(e) => return err(e),
                        };
                        let absence = self
                            .verify_archive_absence(&run)
                            .await
                            .err()
                            .map(|e| format!("{e:#}"));
                        let store = self.store.lock().unwrap();
                        let mut continuation = crate::continuation::view(&store.data, &run);
                        if let Some(error) = absence {
                            for (label, capability) in [
                                ("Resume", &mut continuation.resume),
                                ("Launch again", &mut continuation.launch_again),
                            ] {
                                if capability.enabled {
                                    capability.enabled = false;
                                    capability.reason = format!("{label} unavailable: {error}");
                                }
                            }
                        }
                        Response::Continuations {
                            ok: true,
                            continuation,
                        }
                    }
                    Err(e) => err(e),
                }
            }
            Request::PreviewContinuation { run_id, action } => {
                match self.continuation_preview(&run_id, action).await {
                    Ok(continuation_preview) => Response::ContinuationPreview {
                        ok: true,
                        continuation_preview,
                    },
                    Err(e) => err(e),
                }
            }
            Request::ContinueRun {
                request_id,
                expected,
            } => match self.continue_run(&request_id, &expected).await {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::ContinuationStatus { request_id } => {
                match self.continuation_status(&request_id).await {
                    Ok(run) => Response::WorkflowLaunchStatus { ok: true, run },
                    Err(e) => err(e),
                }
            }
            Request::Planning => Response::Planning {
                ok: true,
                planning: self.store.lock().unwrap().data.planning.clone(),
            },
            Request::SetDefaultWorkstream {
                project_id,
                workstream_id,
            } => {
                let result = self.store.lock().unwrap().planning_edit(|d| {
                    crate::planning::check_workstream(d, &project_id, &workstream_id)?;
                    d.planning
                        .project_workstreams
                        .insert(project_id, workstream_id);
                    Ok(())
                });
                match result {
                    Ok(()) => Response::Done { ok: true },
                    Err(e) => err(e),
                }
            }
            Request::RegisterMap {
                map_id,
                project_id,
                host,
                path,
                workstream_id,
            } => match self
                .register_map(map_id, &project_id, &host, &path, workstream_id.as_deref())
                .await
            {
                Ok(map) => Response::Map { ok: true, map },
                Err(e) => err(e),
            },
            Request::ReleaseRetiredTicket {
                map_id,
                ticket,
                registration_revision,
            } => {
                let result = self.store.lock().unwrap().release_retired_ticket(
                    &map_id,
                    ticket,
                    registration_revision,
                );
                match result {
                    Ok(released) => match self.refresh_map(&map_id).await {
                        Ok(map) => Response::Map { ok: true, map },
                        // The number is already free and saved. A refused or
                        // failed refresh must not report the release as failed
                        // (a retry would say "not retired"); the next sweep
                        // re-reads the map.
                        Err(_) => Response::Map {
                            ok: true,
                            map: self
                                .store
                                .lock()
                                .unwrap()
                                .data
                                .planning
                                .maps
                                .iter()
                                .find(|m| m.id == map_id)
                                .cloned()
                                .unwrap_or(released),
                        },
                    },
                    Err(e) => err(e),
                }
            }
            Request::RefreshMap { map_id } => match self.refresh_map(&map_id).await {
                Ok(map) => Response::Map { ok: true, map },
                Err(e) => err(e),
            },
            Request::PreviewMapLifecycle { map_id, action } => {
                let preview = self
                    .store
                    .lock()
                    .unwrap()
                    .data
                    .map_lifecycle_preview(&map_id, action);
                match preview {
                    Ok(lifecycle_preview) => Response::MapLifecyclePreview {
                        ok: true,
                        lifecycle_preview,
                    },
                    Err(e) => err(e),
                }
            }
            Request::ApplyMapLifecycle {
                map_id,
                action,
                registration_revision,
            } => match self
                .apply_map_lifecycle(&map_id, action, registration_revision)
                .await
            {
                Ok(Some(map)) => Response::Map { ok: true, map },
                Ok(None) => Response::Done { ok: true },
                Err(e) => err(e),
            },
            Request::PrepareMapDecision {
                map_id,
                ticket,
                authority,
                revision,
                request_id,
                answer,
            } => {
                match self
                    .prepare_map_decision(
                        &map_id,
                        ticket,
                        authority,
                        revision,
                        &request_id,
                        &answer,
                    )
                    .await
                {
                    Ok(decision) => Response::DecisionStatus { ok: true, decision },
                    Err(error) => err(error),
                }
            }
            Request::MapDecisionStatus {
                map_id,
                ticket,
                request_id,
            } => match self.map_decision_status(&map_id, ticket, &request_id).await {
                Ok(decision) => Response::DecisionStatus { ok: true, decision },
                Err(error) => err(error),
            },
            Request::ResolveMapDecision {
                map_id,
                ticket,
                authority,
                revision,
                request_id,
                answer,
            } => match self
                .resolve_map_decision(&map_id, ticket, authority, revision, request_id, answer)
                .await
            {
                Ok(map) => Response::MapDecision {
                    ok: true,
                    map: Some(map),
                    outcome: crate::planning::DecisionOutcome::Committed,
                },
                Err(e) => Response::MapDecision {
                    ok: true,
                    map: None,
                    outcome: if e.is::<crate::planning::DecisionRefused>() {
                        crate::planning::DecisionOutcome::Refused {
                            error: e.to_string(),
                        }
                    } else {
                        crate::planning::DecisionOutcome::Uncertain {
                            error: e.to_string(),
                        }
                    },
                },
            },
            Request::Wayfinder { .. } => err(anyhow::anyhow!(
                "Wayfinder must pass the shared source authentication admission"
            )),
            Request::PreviewSource { request, options } => {
                match self.source_preview(&request, &options).await {
                    Ok(source_preview) => Response::SourcePreview {
                        ok: true,
                        source_preview,
                    },
                    Err(e) => err(e),
                }
            }
            Request::PreviewSourceBatch {
                map_id,
                tickets,
                options,
            } => match self.source_batch_preview(&map_id, tickets, options).await {
                Ok(batch_preview) => Response::SourceBatchPreview {
                    ok: true,
                    batch_preview,
                },
                Err(e) => err(e),
            },
            Request::RederiveBatchRow {
                expected,
                ticket_digest,
            } => match self.rederive_batch_row(&expected, &ticket_digest).await {
                Ok(source_preview) => Response::SourcePreview {
                    ok: true,
                    source_preview,
                },
                Err(e) => err(e),
            },
            Request::LaunchSource {
                request_id,
                expected,
            } => match self.launch_source(&request_id, &expected).await {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::SourceLaunchStatus { request_id } => Response::WorkflowLaunchStatus {
                ok: true,
                run: self
                    .store
                    .lock()
                    .unwrap()
                    .source_request(&request_id)
                    .cloned(),
            },
            Request::Artifacts => self.artifact_response(),
            Request::AttachArtifact {
                scope,
                reference,
                artifact_id,
                group,
                title,
            } => {
                let prepared = match reference {
                    Some(reference) => match self.prepare_artifact(reference, group).await {
                        Ok(prepared) => Some(prepared),
                        Err(e) => return err(e),
                    },
                    None => None,
                };
                match self.store.lock().unwrap().attach_prepared_artifact(
                    scope,
                    artifact_id,
                    &title,
                    prepared,
                ) {
                    Ok(artifact) => Response::Artifact { ok: true, artifact },
                    Err(e) => err(e),
                }
            }
            Request::PreviewArtifactMap {
                artifact_id,
                project_id,
            } => match self.artifact_map_location(&artifact_id, &project_id).await {
                Ok((host, checkout, path)) => Response::ArtifactMapPreview {
                    ok: true,
                    project_id,
                    host,
                    checkout,
                    path,
                },
                Err(e) => err(e),
            },
            Request::SetArtifactType {
                artifact_id,
                owner_override,
            } => match self
                .store
                .lock()
                .unwrap()
                .set_artifact_type(&artifact_id, owner_override)
            {
                Ok(artifact) => Response::Artifact { ok: true, artifact },
                Err(e) => err(e),
            },
            Request::RegisterArtifactMap {
                artifact_id,
                project_id,
                checkout,
                path,
            } => match self
                .register_artifact_map(&artifact_id, &project_id, &checkout, &path)
                .await
            {
                Ok(map) => Response::Map { ok: true, map },
                Err(e) => err(e),
            },
            Request::OpenMarkview {
                artifact_id,
                review,
            } => match self.open_markview(&artifact_id, review).await {
                Ok((session, reused)) => Response::MarkviewSession {
                    ok: true,
                    url: session.url(),
                    session: session.public(),
                    reused,
                },
                Err(e) => err(anyhow::anyhow!("{e:#}")),
            },
            Request::StopMarkview { session_id } => match self.stop_markview(&session_id).await {
                Ok(()) => Response::Done { ok: true },
                Err(e) => err(anyhow::anyhow!("{e:#}")),
            },
            Request::DetachArtifact {
                attachment_id,
                expected_revision,
            } => {
                match self
                    .store
                    .lock()
                    .unwrap()
                    .detach_artifact(&attachment_id, expected_revision)
                {
                    Ok(()) => Response::Done { ok: true },
                    Err(e) => err(e),
                }
            }
            Request::ReportPush {
                run_id,
                report_id,
                repository,
                reference,
                sha,
            } => match self.store.lock().unwrap().report_push(
                &run_id,
                &report_id,
                &repository,
                &reference,
                sha.as_deref(),
            ) {
                Ok(push_report) => Response::PushReport {
                    ok: true,
                    push_report,
                },
                Err(e) => err(e),
            },
            Request::ReportArtifact {
                run_id,
                report_id,
                reference,
                group,
                title,
                handoff,
                declared_type,
                type_detection: _,
            } => {
                if matches!(
                    &reference,
                    crate::artifacts::ArtifactReference::ExecutionFile { .. }
                ) {
                    return err(anyhow::anyhow!(
                        "local agent reports cannot supply execution-host file observations"
                    ));
                }
                let detection = match &reference {
                    crate::artifacts::ArtifactReference::File { host, .. } if host == "local" => {
                        None
                    }
                    crate::artifacts::ArtifactReference::File { host, path } => {
                        let result = match self.source_binding(host, String::new(), path.clone()) {
                            Ok(source) => self
                                .source_call(
                                    &source,
                                    crate::planning::SourceOperation::InspectArtifact {
                                        path: path.clone(),
                                    },
                                )
                                .await
                                .ok()
                                .and_then(|r| r.artifact_detection),
                            Err(_) => None,
                        };
                        result.map(|mut d| {d.host=host.clone(); if d.path!=*path {d.verified=false;d.reason="Source identity differs from the reported path; verification unavailable".into();} d})
                    }
                    crate::artifacts::ArtifactReference::ExecutionFile { .. } => None,
                    _ => None,
                };
                let prepared = match self.prepare_artifact(reference, group).await {
                    Ok(prepared) => prepared,
                    Err(e) => return err(e),
                };
                match self.store.lock().unwrap().report_prepared_artifact(
                    &run_id,
                    &report_id,
                    &title,
                    handoff,
                    prepared.with_types(declared_type, detection),
                ) {
                    Ok(artifact) => Response::Artifact { ok: true, artifact },
                    Err(e) => err(e),
                }
            }
            Request::AckAttention { item_id, version } => {
                match self.store.lock().unwrap().ack_attention(&item_id, version) {
                    Ok(()) => Response::Done { ok: true },
                    Err(e) => err(e),
                }
            }
            Request::AcknowledgeArtifact { attention_id } => match self
                .store
                .lock()
                .unwrap()
                .acknowledge_artifact(&attention_id)
            {
                Ok(()) => Response::Done { ok: true },
                Err(e) => err(e),
            },
            Request::WatchRepository {
                project_id,
                repository,
                owner_login,
                enabled,
            } => {
                let added = self.store.lock().unwrap().watch_repository(
                    &project_id,
                    &repository,
                    &owner_login,
                    enabled,
                );
                match added {
                    Ok(()) => {
                        if enabled {
                            if let Ok(repo) = crate::artifacts::repository(&repository) {
                                // Reply now; the check lands on the card when it finishes.
                                let hub = self.clone();
                                tokio::spawn(async move {
                                    hub.check_added_watch(&project_id, &repo).await;
                                });
                            }
                        }
                        Response::Done { ok: true }
                    }
                    Err(e) => err(e),
                }
            }
            Request::RefreshGitHub => {
                if !self.github_press_allowed() {
                    return self.artifact_response();
                }
                match self.refresh_github().await {
                    Ok(()) => self.artifact_response(),
                    Err(e) => err(e),
                }
            }
            Request::WorkstreamHistory {
                workstream_id,
                cursor,
                report_day,
            } => {
                let source = {
                    let store = self.store.lock().unwrap();
                    store
                        .data
                        .workstreams
                        .iter()
                        .find(|w| w.id == workstream_id)
                        .map(|w| {
                            (
                                store.ledger_path(),
                                store.history_deletions(),
                                w.project_id.clone(),
                            )
                        })
                };
                match source {
                    Some((path, deleted, project_id)) => {
                        let source = crate::history::Source {
                            path,
                            deleted,
                            project_id,
                            workstream_id,
                        };
                        let mut reader = self.history_reader.clone().lock_owned().await;
                        match tokio::task::spawn_blocking(move || {
                            reader.page(source, cursor.as_deref(), report_day)
                        })
                        .await
                        {
                            Ok(history) => Response::WorkstreamHistory { ok: true, history },
                            Err(_) => err(anyhow::anyhow!("history worker unavailable")),
                        }
                    }
                    None => err(anyhow::anyhow!("unknown workstream {workstream_id}")),
                }
            }
            Request::Ledger { workstream_id } => match self.store.lock().unwrap().ledger_read() {
                Ok(mut ledger) => {
                    ledger.events.retain(|e| {
                        workstream_id
                            .as_ref()
                            .is_none_or(|id| e.workstream_id.as_ref() == Some(id))
                    });
                    Response::Ledger {
                        ok: true,
                        events: ledger.events,
                        skipped_records: ledger.skipped_records,
                    }
                }
                Err(e) => err(e),
            },
            Request::DeleteLedgerEvent { event_id } => {
                match self.store.lock().unwrap().delete_ledger_event(&event_id) {
                    Ok(()) => Response::LedgerDeleted { ok: true },
                    Err(e) => err(e),
                }
            }
            Request::Overview => {
                let s = self.store.lock().unwrap();
                let no_snapshot = Ok(Vec::new());
                let stale_runs = s
                    .data
                    .runs
                    .iter()
                    .filter_map(|r| Some((r.id.clone(), self.stale_notice(r, &no_snapshot)?)))
                    .collect();
                Response::Overview {
                    stale_runs,
                    unverified_archives: s.data.unverified_archives.clone(),
                    ok: true,
                    ledger_error: s.storage_warning(),
                    herdr_session: self.herdr.session.clone(),
                    projects: s.ranked_projects(),
                    workstreams: s.ranked_workstreams(),
                    workflows: s.data.workflows.clone(),
                    unknown_workstreams: s
                        .unknown_workstreams()
                        .into_iter()
                        .map(|(id, runs)| UnknownWorkstream {
                            label: format!("unknown workstream {id}"),
                            id,
                            runs,
                            read_only: true,
                        })
                        .collect(),
                    queue_acks: s.data.queue_acks.clone(),
                }
            }
            Request::ConfigureProject {
                project_id,
                default_host,
                checkouts,
            } => match self.store.lock().unwrap().configure_project(
                &project_id,
                default_host,
                checkouts,
            ) {
                Ok(project) => Response::Project { ok: true, project },
                Err(e) => err(e),
            },
            Request::SaveWorkflow {
                project_id,
                workflow_id,
                fields,
            } => match self.store.lock().unwrap().save_workflow(
                &project_id,
                workflow_id.as_deref(),
                fields,
            ) {
                Ok(workflow) => Response::Workflow { ok: true, workflow },
                Err(e) => err(e),
            },
            Request::PreviewWorkflow {
                workstream_id,
                options,
            } => {
                let preview = {
                    let store = self.store.lock().unwrap();
                    crate::workflow::resolve_settings(&store.data, &workstream_id, &options)
                };
                match preview {
                    Ok(preview) => match self.verify_workflow_host(&preview).await {
                        Ok(()) => Response::Preview { ok: true, preview },
                        Err(e) => err(e),
                    },
                    Err(e) => err(e),
                }
            }
            Request::WorkflowLaunchStatus { request_id } => Response::WorkflowLaunchStatus {
                ok: true,
                run: self
                    .store
                    .lock()
                    .unwrap()
                    .workflow_request(&request_id)
                    .cloned(),
            },
            Request::LaunchWorkflow {
                request_id,
                workstream_id,
                options,
                expected,
            } => {
                if let Some(run) = self
                    .store
                    .lock()
                    .unwrap()
                    .workflow_request(&request_id)
                    .cloned()
                {
                    return if run.workstream_id == workstream_id
                        && run.launch.as_ref() == Some(expected.as_ref())
                        && options.agrees_with(&expected)
                    {
                        Response::Run { ok: true, run }
                    } else {
                        err(anyhow::anyhow!(
                            "confirmation ID already belongs to different launch settings"
                        ))
                    };
                }
                let settings = crate::workflow::resolve_settings(
                    &self.store.lock().unwrap().data,
                    &workstream_id,
                    &options,
                );
                match settings {
                    Ok(settings) if settings == *expected => {
                        if let Err(e) = self.verify_workflow_host(&settings).await {
                            return err(e);
                        }
                        let cwd = settings.cwd.clone();
                        let cli = settings.cli.clone();
                        let host = settings.host.clone();
                        let agent_kind = settings.agent_kind;
                        match self
                            .launch_configured(
                                &workstream_id,
                                LaunchSelection {
                                    cwd: &cwd,
                                    cli: &cli,
                                    host: &host,
                                    agent_kind,
                                },
                                Some(settings),
                                Some((&request_id, &options)),
                            )
                            .await
                        {
                            Ok(run) => Response::Run { ok: true, run },
                            Err(e) => err(e),
                        }
                    }
                    Ok(_) => err(anyhow::anyhow!(
                        "launch settings changed; preview again before launching"
                    )),
                    Err(e) => err(e),
                }
            }
            Request::ResolveReference { reference } => {
                let store = self.store.lock().unwrap();
                if reference.contains('/') {
                    match store.resolve_workstream(&reference) {
                        Ok(w) => Response::Workstream {
                            ok: true,
                            workstream: w.clone(),
                        },
                        Err(e) => err(e),
                    }
                } else {
                    match store.resolve_project(&reference) {
                        Ok(p) => Response::Project {
                            ok: true,
                            project: p.clone(),
                        },
                        Err(e) => err(e),
                    }
                }
            }
            Request::EditProject {
                project_id,
                name,
                slug,
            } => match self
                .store
                .lock()
                .unwrap()
                .edit_project(&project_id, &name, &slug)
            {
                Ok(project) => Response::Project { ok: true, project },
                Err(e) => err(e),
            },
            Request::EditWorkstream {
                workstream_id,
                name,
                slug,
            } => match self
                .store
                .lock()
                .unwrap()
                .edit_workstream(&workstream_id, &name, &slug)
            {
                Ok(workstream) => Response::Workstream {
                    ok: true,
                    workstream,
                },
                Err(e) => err(e),
            },
            Request::CreateProject { name, slug } => {
                match self
                    .store
                    .lock()
                    .unwrap()
                    .create_project_with_slug(&name, slug.as_deref())
                {
                    Ok(project) => Response::Project { ok: true, project },
                    Err(e) => err(e),
                }
            }
            Request::CreateWorkstream {
                project_id,
                name,
                slug,
            } => {
                match self.store.lock().unwrap().create_workstream_with_slug(
                    &project_id,
                    &name,
                    slug.as_deref(),
                ) {
                    Ok(workstream) => Response::Workstream {
                        ok: true,
                        workstream,
                    },
                    Err(e) => err(e),
                }
            }
            Request::SetProjectPriority {
                project_id,
                priority,
            } => {
                match self
                    .store
                    .lock()
                    .unwrap()
                    .set_project_priority(&project_id, priority)
                {
                    Ok(project) => Response::Project { ok: true, project },
                    Err(e) => err(e),
                }
            }
            Request::SetWorkstreamPriority {
                workstream_id,
                priority,
            } => {
                match self
                    .store
                    .lock()
                    .unwrap()
                    .set_workstream_priority(&workstream_id, priority)
                {
                    Ok(workstream) => Response::Workstream {
                        ok: true,
                        workstream,
                    },
                    Err(e) => err(e),
                }
            }
            Request::MoveProject {
                project_id,
                direction,
            } => match self
                .store
                .lock()
                .unwrap()
                .move_project(&project_id, direction)
            {
                Ok(project) => Response::Project { ok: true, project },
                Err(e) => err(e),
            },
            Request::MoveWorkstream {
                workstream_id,
                direction,
            } => match self
                .store
                .lock()
                .unwrap()
                .move_workstream(&workstream_id, direction)
            {
                Ok(workstream) => Response::Workstream {
                    ok: true,
                    workstream,
                },
                Err(e) => err(e),
            },
            Request::AcknowledgeUncertainInput { run_id, expected } => match self
                .store
                .lock()
                .unwrap()
                .acknowledge_uncertain_inputs(&run_id, &expected)
            {
                Ok(run) => Response::Run { ok: true, run },
                Err(error) => err(error),
            },
            Request::DecideTrust {
                run_id,
                request_id,
                allow,
            } => match self.decide_trust(&run_id, &request_id, allow).await {
                Ok(run) => Response::RunView { ok: true, run },
                Err(e) => err(e),
            },
            Request::LaunchRun {
                agent_kind,
                workstream_id,
                cwd,
                cli,
                host,
                prompt,
            } => {
                let launch = match authenticated_settings.map(Ok).unwrap_or_else(|| {
                    self.direct_launch(
                        &workstream_id,
                        &cwd,
                        cli.as_deref(),
                        prompt.as_deref(),
                        host.as_deref(),
                        agent_kind,
                    )
                }) {
                    Ok(v) => v,
                    Err(e) => return err(e),
                };
                let cli = launch.cli.clone();
                let host = launch.host.clone();
                let host = host.as_str();
                let cwd = launch.cwd.clone();
                let agent_kind = launch.agent_kind;
                if host != LOCAL_HOST {
                    if let Err(error) = self.preflight_remote_direct(host, &cwd).await {
                        return err(error);
                    }
                }
                match self
                    .launch_configured(
                        &workstream_id,
                        LaunchSelection {
                            cwd: &cwd,
                            cli: &cli,
                            host,
                            agent_kind,
                        },
                        Some(launch),
                        None,
                    )
                    .await
                {
                    Ok(run) => Response::Run { ok: true, run },
                    Err(e) => err(e),
                }
            }
            Request::Settings => Response::Settings {
                ok: true,
                settings: self.settings_view(),
            },
            Request::SaveSettings { revision, config } => {
                match self.save_settings(revision, config).await {
                    Ok(settings) => Response::Settings { ok: true, settings },
                    Err(error) => err(error),
                }
            }
            Request::Hosts => Response::Hosts {
                ok: true,
                hosts: self.host_views(),
            },
            Request::DismissHost { host_id, outage } => {
                let link = self.remotes.lock().unwrap().get(&host_id).cloned();
                match link {
                    Some(l) => {
                        if let Err(e) = l.dismiss(outage) {
                            return err(e);
                        }
                        Response::Hosts {
                            ok: true,
                            hosts: self.host_views(),
                        }
                    }
                    None => err(anyhow::anyhow!("unknown host {host_id}")),
                }
            }
            Request::RebindHost { host_id, spoke_id } => {
                let link = self.remotes.lock().unwrap().get(&host_id).cloned();
                match link {
                    Some(l) => match l.rebind(&spoke_id).await {
                        Ok(()) => Response::Hosts {
                            ok: true,
                            hosts: self.host_views(),
                        },
                        Err(e) => err(e),
                    },
                    None => err(anyhow::anyhow!("unknown host {host_id}")),
                }
            }
            Request::PreviewDeletion { target } => match self.preview_deletion(&target).await {
                Ok(deletion_preview) => Response::DeletionPreview {
                    ok: true,
                    deletion_preview,
                },
                Err(e) => self.deletion_error(e, &target),
            },
            Request::DeleteRecords {
                expected,
                confirmation,
            } => match self.delete_records(&expected, &confirmation).await {
                Ok(()) => Response::Done { ok: true },
                Err(e) => self.deletion_error(e, &expected.target),
            },
            Request::SetScopeArchived {
                scope,
                archived,
                anyway,
            } => match self.set_scope_archived(&scope, archived, anyway).await {
                Ok(blockers) => Response::ScopeLifecycle {
                    ok: blockers.is_empty(),
                    error: (!blockers.is_empty()).then(|| {
                        "Archive blocked; open the listed runs to resolve these items".into()
                    }),
                    blockers,
                },
                Err(e) => err(e),
            },
            Request::ObserveMcpClient { .. } => err(anyhow::anyhow!(
                "Native client metadata requires its authenticated local bridge connection"
            )),
            Request::DismissExitedApproval {
                run_id,
                expected_exited_ms,
            } => match self
                .store
                .lock()
                .unwrap()
                .dismiss_exited_approval(&run_id, expected_exited_ms)
            {
                Ok(()) => Response::Done { ok: true },
                Err(e) => err(e),
            },
            Request::ConfirmControlRunning {
                run_id,
                request_id,
                expected,
            } => match self
                .confirm_control_running(&run_id, &request_id, expected)
                .await
            {
                Ok(controls) => Response::RunControls { ok: true, controls },
                Err(e) => err(e),
            },
            Request::RunControls { run_id } => match self.run_controls(&run_id).await {
                Ok(controls) => Response::RunControls { ok: true, controls },
                Err(e) => err(e),
            },
            Request::KeepAutoCloseOpen {
                run_id,
                expected_started_ms,
            } => match self
                .keep_auto_close_open(&run_id, expected_started_ms)
                .await
            {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::CloseAutoCloseNow {
                run_id,
                expected_started_ms,
            } => match self.auto_close_execute(&run_id, expected_started_ms).await {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::ControlRun {
                run_id,
                request_id,
                action,
                expected,
            } => match self
                .control_run(&run_id, &request_id, action, expected)
                .await
            {
                Ok(controls) => Response::RunControls { ok: true, controls },
                Err(e) => err(e),
            },
            Request::ArchiveRun { run_id, anyway } => match self.archive_run(&run_id, anyway).await
            {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::ArchiveRunUnverified { run_id } => {
                match self.archive_run_unverified(&run_id).await {
                    Ok(run) => Response::Run { ok: true, run },
                    Err(e) => err(e),
                }
            }
            Request::ArchiveScopeUnverified { scope, anyway } => {
                match self
                    .set_scope_archived_with(&scope, true, anyway, true)
                    .await
                {
                    Ok(blockers) => Response::ScopeLifecycle {
                        ok: blockers.is_empty(),
                        error: (!blockers.is_empty()).then(|| {
                            "Archive blocked; open the listed runs to resolve these items".into()
                        }),
                        blockers,
                    },
                    Err(e) => err(e),
                }
            }
            Request::RestoreRun { run_id } => match self
                .store
                .lock()
                .unwrap()
                .set_run_archived(&run_id, false, false)
            {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::NameRun {
                run_id,
                agent_kind,
                custom_name,
            } => match self.store.lock().unwrap().name_run(
                &run_id,
                agent_kind,
                custom_name.as_deref(),
            ) {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::RunSummariesV1 {
                cursor,
                limit,
                filter,
            } => {
                let (selected, local_outage) = {
                    let store = self.store.lock().unwrap();
                    let local_outage = store.data.host_outages.contains_key(&self.herdr.session);
                    let pending: HashSet<_> = store
                        .data
                        .questions
                        .iter()
                        .filter(|q| q.status.is_open())
                        .map(|q| q.run_id.as_str())
                        .collect();
                    let attention_ids: HashSet<String> = if filter.attention {
                        store
                            .data
                            .runs
                            .iter()
                            .filter(|r| {
                                pending.contains(r.id.as_str())
                                    || r.completion_needs_attention()
                                    || r.attention_since_ms.is_some()
                                    || r.awaiting_owner.is_some()
                                    || r.pending_native_approval()
                                    || r.controls_unsettled()
                                    || claim_attention(&store.data, r)
                                    || !r.unacknowledged_input_ids().is_empty()
                                    || store.data.unresolved_prompt(&r.id)
                                    || (affected_by_outage(
                                        r,
                                        LOCAL_HOST,
                                        &self.herdr.session,
                                        None,
                                    ) && local_outage)
                                    || store.data.hosts.iter().any(|h| {
                                        h.link_status.as_ref().is_some_and(|status| {
                                            status.state != HostState::Connected
                                                && affected_by_outage(
                                                    r,
                                                    &h.id,
                                                    status
                                                        .herdr_session
                                                        .as_deref()
                                                        .unwrap_or_default(),
                                                    h.spoke_id.as_deref(),
                                                )
                                        })
                                    })
                            })
                            .map(|r| r.id.clone())
                            .collect()
                    } else {
                        HashSet::new()
                    };
                    let search = filter.search.as_deref().unwrap_or("").trim().to_lowercase();
                    let search_matches = (!search.is_empty()).then(|| {
                        store
                            .data
                            .runs
                            .iter()
                            .filter(|r| {
                                let workstream = store
                                    .data
                                    .workstreams
                                    .iter()
                                    .find(|w| w.id == r.workstream_id);
                                let project = workstream.and_then(|w| {
                                    store.data.projects.iter().find(|p| p.id == w.project_id)
                                });
                                std::iter::once(r.display_name())
                                    .chain(std::iter::once(r.id.clone()))
                                    .chain(
                                        workstream
                                            .into_iter()
                                            .flat_map(|w| [w.name.clone(), w.slug.clone()]),
                                    )
                                    .chain(
                                        project
                                            .into_iter()
                                            .flat_map(|p| [p.name.clone(), p.slug.clone()]),
                                    )
                                    .any(|name| name.to_lowercase().contains(&search))
                            })
                            .map(|r| r.id.clone())
                            .collect::<HashSet<_>>()
                    });
                    let page = crate::run_list::select(
                        &store.data.runs,
                        cursor.as_deref(),
                        limit,
                        &filter,
                        search_matches.as_ref(),
                        filter.attention.then_some(&attention_ids),
                    )
                    .map(|page| {
                        (
                            page.indices
                                .iter()
                                .map(|&i| store.data.runs[i].clone())
                                .collect::<Vec<_>>(),
                            page.total,
                            page.next_cursor,
                        )
                    });
                    (page, local_outage)
                };
                match selected {
                    Err(e) => err(e),
                    Ok((runs, total, next_cursor)) => {
                        let mut summaries = Vec::new();
                        let mut snapshots = BTreeMap::new();
                        if local_outage {
                            if let Some(snapshot) = self.host_snapshot.lock().unwrap().clone() {
                                snapshots.insert(LOCAL_HOST.to_owned(), snapshot);
                            }
                        }
                        for run in runs {
                            let host = run.host.clone();
                            if !snapshots.contains_key(&host) {
                                snapshots.insert(host.clone(), self.host_panes(&host).await);
                            }
                            summaries.push(self.view(run, &snapshots[&host]).await.into());
                        }
                        Response::RunSummariesV1 {
                            ok: true,
                            version: 1,
                            runs: summaries,
                            total,
                            next_cursor,
                        }
                    }
                }
            }
            Request::RunSummaryV1 { run_id } => match self.recorded_run(&run_id) {
                Ok(run) => {
                    let panes = self.host_panes(&run.host).await;
                    Response::RunSummaryV1 {
                        ok: true,
                        version: 1,
                        run: self.view(run, &panes).await.into(),
                    }
                }
                Err(e) => err(e),
            },
            Request::RunDetailV1 { run_id } => match self.recorded_run(&run_id) {
                Ok(run) => {
                    let panes = self.host_panes(&run.host).await;
                    let mut view = self.view(run, &panes).await;
                    view.owner_prompts = self.store.lock().unwrap().deliveries_for(&run_id);
                    view.send_control = Some(Box::new(self.prompt_gate(&view.run, &panes)));
                    Response::RunView {
                        ok: true,
                        run: view,
                    }
                }
                Err(e) => err(e),
            },
            Request::OwnerPrompts { run_id } => match self.owner_prompts(&run_id).await {
                Ok(response) => response,
                Err(e) => err(e),
            },
            Request::QueueOwnerPrompt {
                run_id,
                request_id,
                content,
            } => match self
                .queue_owner_prompt(&run_id, &request_id, &content)
                .await
            {
                Ok(response) => response,
                Err(e) => err(e),
            },
            Request::EditOwnerPrompt {
                run_id,
                request_id,
                content,
            } => {
                let edited =
                    self.store
                        .lock()
                        .unwrap()
                        .edit_delivery(&run_id, &request_id, &content);
                match edited {
                    Ok(_) => match self.owner_prompts(&run_id).await {
                        Ok(response) => response,
                        Err(e) => err(e),
                    },
                    Err(e) => err(e),
                }
            }
            Request::DropOwnerPrompt { run_id, request_id } => {
                let dropped = self
                    .store
                    .lock()
                    .unwrap()
                    .drop_delivery(&run_id, &request_id);
                match dropped {
                    Ok(_) => match self.owner_prompts(&run_id).await {
                        Ok(response) => response,
                        Err(e) => err(e),
                    },
                    Err(e) => err(e),
                }
            }
            Request::AdoptPane {
                agent_kind,
                workstream_id,
                pane_id,
            } => {
                let kind = agent_kind
                    .unwrap_or_else(|| self.store.lock().unwrap().data.launch_defaults.agent_kind);
                match self.adopt(&workstream_id, &pane_id, kind).await {
                    Ok(run) => Response::Run { ok: true, run },
                    Err(e) => err(e),
                }
            }
            Request::FocusRun { run_id } => match self.focus(&run_id).await {
                Ok(v) => Response::RunView { ok: true, run: v },
                Err(e) => err(e),
            },
            Request::ReportStatus {
                run_id,
                message,
                completed,
                completion_outcome,
            } => {
                self.capture_reporting_session(&run_id).await;
                match self.store.lock().unwrap().report_completion_outcome(
                    &run_id,
                    &message,
                    completed,
                    completion_outcome,
                ) {
                    Ok(run) => Response::Run { ok: true, run },
                    Err(e) => err(e),
                }
            }
            Request::AskQuestion {
                run_id,
                text,
                choices,
            } => {
                self.capture_reporting_session(&run_id).await;
                match self
                    .store
                    .lock()
                    .unwrap()
                    .ask_question(&run_id, &text, &choices)
                {
                    Ok(question) => Response::Question { ok: true, question },
                    Err(e) => err(e),
                }
            }
            Request::AskQuestionBatch {
                run_id,
                request_id,
                questions,
            } => {
                self.capture_reporting_session(&run_id).await;
                match self
                    .store
                    .lock()
                    .unwrap()
                    .ask_question_batch(&run_id, &request_id, questions)
                {
                    Ok(view) => Response::QuestionBatch { ok: true, view },
                    Err(e) => err(e),
                }
            }
            Request::GetQuestionBatch { run_id, batch_id } => {
                match self
                    .store
                    .lock()
                    .unwrap()
                    .question_batch(&run_id, &batch_id)
                {
                    Ok(view) => Response::QuestionBatch { ok: true, view },
                    Err(e) => err(e),
                }
            }
            Request::AnswerQuestionBatch {
                batch_id,
                submission,
            } => {
                let result = self
                    .store
                    .lock()
                    .unwrap()
                    .answer_question_batch(&batch_id, submission);
                match result {
                    Ok(view) => {
                        self.answered.notify_waiters();
                        Response::QuestionBatch { ok: true, view }
                    }
                    Err(e) => err(e),
                }
            }
            Request::WaitAnswer {
                run_id,
                question_id,
                wait_ms,
            } => match self
                .wait_answer(&run_id, &question_id, Duration::from_millis(wait_ms))
                .await
            {
                Ok(question) => Response::Question { ok: true, question },
                Err(e) => err(e),
            },
            Request::AckDelivery {
                run_id,
                question_id,
            } => match self
                .scoped_question(&run_id, &question_id)
                .and_then(|q| self.store.lock().unwrap().confirm_delivery(&q.id))
            {
                Ok(question) => Response::Question { ok: true, question },
                Err(e) => err(e),
            },
            Request::Questions => {
                let store = self.store.lock().unwrap();
                let mut questions = store.data.questions.clone();
                questions.reverse();
                Response::Questions {
                    ok: true,
                    batches: store.data.question_batches.clone(),
                    questions,
                }
            }
            Request::AnswerQuestion {
                question_id,
                answer,
            } => {
                let r = self
                    .store
                    .lock()
                    .unwrap()
                    .answer_question(&question_id, &answer);
                match r {
                    Ok(question) => {
                        self.answered.notify_waiters();
                        Response::Question { ok: true, question }
                    }
                    Err(e) => err(e),
                }
            }
            Request::DismissQuestion { question_id } => {
                match self.dismiss_question(&question_id).await {
                    Ok(question) => Response::Question { ok: true, question },
                    Err(e) => err(e),
                }
            }
            Request::DismissQuestionBatch { batch_id } => {
                match self.dismiss_question_batch(&batch_id).await {
                    Ok(view) => Response::QuestionBatch { ok: true, view },
                    Err(e) => err(e),
                }
            }
            Request::DismissHostWarning { outage_id } => match self
                .store
                .lock()
                .unwrap()
                .dismiss_host_outage(&self.herdr.session, &outage_id)
            {
                Ok(()) => Response::HostWarningDismissed {
                    ok: true,
                    outage_id,
                },
                Err(e) => err(e),
            },
            Request::Panes => {
                let observation = {
                    let mut active = self.host_observations.lock().unwrap();
                    active.upgrade().unwrap_or_else(|| {
                        let observation = Arc::new(tokio::sync::OnceCell::new());
                        *active = Arc::downgrade(&observation);
                        observation
                    })
                };
                // If the initializer is cancelled, one waiter performs the
                // observation. Only overlapping requests share the result.
                let snapshot = observation
                    .get_or_init(|| async {
                        let snapshot = self.herdr.panes().await;
                        *self.host_snapshot.lock().unwrap() = Some(snapshot.clone());
                        snapshot
                    })
                    .await
                    .clone();
                self.record_attention_observation(LOCAL_HOST, &snapshot);
                let (panes, error) = match snapshot {
                    Ok(p) => (Some(p), None),
                    Err(e) => (None, Some(e)),
                };
                let mut store = self.store.lock().unwrap();
                let outage = match store.observe_host(&self.herdr.session, error.is_some()) {
                    Ok(outage) => outage,
                    Err(e) => return err(e),
                };
                let affected_run_ids = if error.is_some() {
                    store
                        .data
                        .runs
                        .iter()
                        .filter(|r| affected_by_outage(r, LOCAL_HOST, &self.herdr.session, None))
                        .map(|r| r.id.clone())
                        .collect()
                } else {
                    vec![]
                };
                let tracked_panes = panes
                    .iter()
                    .flatten()
                    .filter_map(|pane| {
                        store
                            .data
                            .runs
                            .iter()
                            .find(|run| tracks_local_pane(run, pane, &self.herdr.session))
                            .map(|run| (pane.pane_id.clone(), run.id.clone()))
                    })
                    .collect();
                Response::Panes {
                    ok: true,
                    herdr_session: self.herdr.session.clone(),
                    panes,
                    error,
                    outage,
                    affected_run_ids,
                    tracked_panes,
                }
            }
        }
    }
}

/// Herdr refused the launch line before queuing input, so the command never ran.
/// A fresh start is then proven never started. A resume reuses a run whose
/// original agent did run, so it records the failure without that proof.
fn record_line_limit_refusal(run: &mut Run, resumed: bool, message: &str) {
    run.status = RunStatus::Failed;
    run.start_refused_before_input = !resumed;
    run.detail = format!(
        "{} refused before any input reached the shell: {message}",
        if resumed { "Resume" } else { "Launch" }
    );
}

impl Hub {
    async fn wayfinder_preview(
        &self,
        map: &str,
        ticket: u32,
    ) -> Result<crate::planning::SourcePreview> {
        let map_id = crate::planning::resolve_command_map(&self.store.lock().unwrap().data, map)?;
        let request = crate::planning::SourceRequest::Map { map_id, ticket };
        self.source_preview(&request, &crate::planning::SourceOptions::default())
            .await
    }
    async fn source_preview(
        &self,
        request: &crate::planning::SourceRequest,
        options: &crate::planning::SourceOptions,
    ) -> Result<crate::planning::SourcePreview> {
        if let crate::planning::SourceRequest::Map { map_id, .. } = request {
            self.refresh_map(map_id).await?;
        }
        let preview = crate::planning::preview_settings(
            &self.store.lock().unwrap().data,
            request,
            options,
            &self.herdr.session,
        )?;
        self.verify_workflow_host(&preview.settings).await?;
        if let crate::planning::RunSource::Document { reference, .. } = &preview.source {
            let binding =
                self.source_binding(&preview.settings.host, String::new(), String::new())?;
            anyhow::ensure!(
                binding.spoke_id == preview.execution_spoke_id
                    && preview
                        .execution_session
                        .as_ref()
                        .is_none_or(|s| s == &binding.herdr_session),
                "execution host changed while preparing the document"
            );
            self.source_call(
                &binding,
                crate::planning::SourceOperation::CheckDocument {
                    reference: reference.clone(),
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        }
        Ok(preview)
    }
    /// One ordinary single-ticket preview per row; nothing is claimed. A row that
    /// cannot be dispatched carries its reason instead of failing the batch.
    async fn source_batch_preview(
        &self,
        map_id: &str,
        tickets: Vec<crate::planning::BatchTicket>,
        options: crate::planning::SourceOptions,
    ) -> Result<crate::planning::BatchPreview> {
        let tickets = crate::planning::normalize_batch(tickets)?;
        self.refresh_map(map_id).await?;
        let mut rows = Vec::new();
        for t in tickets {
            let request = crate::planning::SourceRequest::Map {
                map_id: map_id.into(),
                ticket: t.ticket,
            };
            let row_options = crate::planning::SourceOptions {
                prompt: t.prompt.clone(),
                ..options.clone()
            };
            let derived = self.derive_batch_row(&request, &row_options).await;
            rows.push(match derived {
                Ok((preview, digest)) => crate::planning::BatchRow {
                    ticket: t.ticket,
                    preview: Some(preview),
                    ticket_digest: Some(digest),
                    error: None,
                },
                Err(e) => crate::planning::BatchRow {
                    ticket: t.ticket,
                    preview: None,
                    ticket_digest: None,
                    error: Some(e.to_string()),
                },
            });
        }
        let mut hosts = crate::planning::host_loads(&self.store.lock().unwrap().data);
        for row in &rows {
            if let Some(p) = &row.preview {
                hosts.entry(p.settings.host.clone()).or_default();
            }
        }
        Ok(crate::planning::BatchPreview { rows, hosts })
    }
    /// Re-derives one row just before it launches. Only its own ticket digest,
    /// eligibility and effective settings must match; sibling changes are tolerated.
    async fn rederive_batch_row(
        &self,
        expected: &crate::planning::SourcePreview,
        ticket_digest: &str,
    ) -> Result<crate::planning::SourcePreview> {
        let changed = |why: String| anyhow::anyhow!("changed since preview: {why}");
        anyhow::ensure!(
            matches!(expected.request, crate::planning::SourceRequest::Map { .. }),
            "batch rows are map tickets"
        );
        if let crate::planning::SourceRequest::Map { map_id, .. } = &expected.request {
            self.refresh_map(map_id)
                .await
                .map_err(|e| changed(e.to_string()))?;
        }
        let (fresh, digest) = self
            .derive_batch_row(&expected.request, &expected.options)
            .await
            .map_err(|e| changed(e.to_string()))?;
        anyhow::ensure!(
            digest == ticket_digest && crate::planning::same_row(expected, &fresh),
            "changed since preview: the ticket or its launch settings changed"
        );
        Ok(fresh)
    }
    /// A row's preview and its ticket digest from one store snapshot, then the
    /// ordinary host verification. Does not refresh the map.
    async fn derive_batch_row(
        &self,
        request: &crate::planning::SourceRequest,
        options: &crate::planning::SourceOptions,
    ) -> Result<(crate::planning::SourcePreview, String)> {
        let (preview, digest) = {
            let store = self.store.lock().unwrap();
            (
                crate::planning::preview_settings(
                    &store.data,
                    request,
                    options,
                    &self.herdr.session,
                )?,
                crate::planning::ticket_digest(&store.data, request)?,
            )
        };
        self.verify_workflow_host(&preview.settings).await?;
        Ok((preview, digest))
    }
    fn source_launch_lock(&self, host: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.source_launches
            .lock()
            .unwrap()
            .entry(host.into())
            .or_default()
            .clone()
    }
    fn recover_unstarted_sources(&self) {
        let candidates: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .filter(|r| {
                matches!(r.status, RunStatus::Launching | RunStatus::Unknown)
                    && matches!(
                        r.source_stage,
                        Some(
                            crate::planning::SourceStage::Preparing
                                | crate::planning::SourceStage::Claimed
                        )
                    )
            })
            .map(|r| (r.id.clone(), r.host.clone()))
            .collect();
        let hosts: HashSet<_> = candidates.iter().map(|(_, host)| host.clone()).collect();
        for host in hosts {
            let lock = self.source_launch_lock(&host);
            let Ok(_idle) = lock.try_lock() else {
                continue;
            };
            for (id, _) in candidates
                .iter()
                .filter(|(_, candidate)| candidate == &host)
            {
                self.set(id, |r| {
                    if matches!(r.status, RunStatus::Launching | RunStatus::Unknown)
                        && matches!(
                            r.source_stage,
                            Some(
                                crate::planning::SourceStage::Preparing
                                    | crate::planning::SourceStage::Claimed
                            )
                        )
                    {
                        r.status = RunStatus::Failed;
                        r.detail =
                            "Source launch stopped before the Herdr attempt; nothing started"
                                .into();
                    }
                });
            }
        }
    }
    fn accepted_source_launch(
        &self,
        request_id: &str,
        expected: &crate::planning::SourcePreview,
    ) -> Result<Option<Run>> {
        let run = self
            .store
            .lock()
            .unwrap()
            .source_request(request_id)
            .cloned();
        if let Some(run) = &run {
            anyhow::ensure!(
                run.source_preview.as_ref() == Some(expected),
                "request ID belongs to another launch"
            );
        }
        Ok(run)
    }
    async fn launch_source(
        self: &Arc<Self>,
        request_id: &str,
        expected: &crate::planning::SourcePreview,
    ) -> Result<Run> {
        crate::planning::valid_id(request_id)?;
        // An accepted receipt is independent of today's endpoint, source or
        // authentication context. It never admits another launch or prompt.
        if let Some(run) = self.accepted_source_launch(request_id, expected)? {
            return Ok(run);
        }
        // Serialize revalidation and claim only against this execution host.
        // Recovery uses the same host gate; other hosts remain independent.
        // Only the host must be known here: an accepted request ID replays its
        // recorded run even if the host's Herdr target is unverified now. The
        // strict target check guards the new-launch path below.
        anyhow::ensure!(
            expected.settings.host == LOCAL_HOST
                || self
                    .remotes
                    .lock()
                    .unwrap()
                    .contains_key(&expected.settings.host),
            "unknown host {}",
            expected.settings.host
        );
        let launch = self.source_launch_lock(&expected.settings.host);
        let _launch = launch.lock().await;
        // Another request may have accepted this ID while the host gate waited.
        if let Some(run) = self.accepted_source_launch(request_id, expected)? {
            return Ok(run);
        }
        // A new execution must retain its previewed selector and a verified target.
        anyhow::ensure!(
            expected.execution_session.as_deref()
                == Some(self.herdr_for(&expected.settings.host)?.session().as_str()),
            "execution session changed after preview"
        );
        anyhow::ensure!(
            self.source_preview(&expected.request, &expected.options)
                .await?
                == *expected,
            "source or launch settings changed; preview again"
        );
        self.take_authentication_admission(&format!("source:{request_id}"), &expected.settings)?;
        let endpoint = self.herdr_for(&expected.settings.host)?;
        let session = endpoint.session();
        let (run, created) = self
            .store
            .lock()
            .unwrap()
            .create_preflighted_source_run(request_id, expected, &session)?;
        if !created {
            return Ok(run);
        }
        if let crate::planning::RunSource::Map {
            map_id,
            ticket,
            revision,
            source,
            registration,
            ..
        } = &expected.source
        {
            let observation = self.observation_lock(map_id);
            let observation_guard = observation.lock().await;
            let result = self
                .source_call(
                    source,
                    crate::planning::SourceOperation::Claim {
                        checkout: source.checkout.clone(),
                        path: source.path.clone(),
                        ticket: *ticket,
                        revision: revision.clone(),
                        token: request_id.into(),
                    },
                )
                .await;
            match result {
                Ok(reply) => {
                    // A failed hub save cannot authorize a process launch; keep the claim for reconciliation.
                    let observed = self.store.lock().unwrap().observe_map(
                        map_id,
                        registration,
                        reply.snapshot.context("claim returned no map"),
                    );
                    if let Err(e) = observed {
                        self.set(&run.id, |r| {
                            r.status = RunStatus::Failed;
                            r.detail = format!("Ticket claimed; no Herdr launch attempted: {e}");
                        });
                        return self.recorded_run(&run.id);
                    }
                    let claimed = self.store.lock().unwrap().update_run(&run.id, |r| {
                        r.source_stage = Some(crate::planning::SourceStage::Claimed)
                    });
                    if let Err(error) = claimed {
                        drop(observation_guard);
                        return self.fail_before_source_launch(&run.id, error).await;
                    }
                }
                Err(e) => {
                    let uncertain =
                        matches!(e.kind.as_str(), "link_lost" | "timeout" | "ambiguous");
                    self.set(&run.id, |r| {
                        // Regardless of the claim reply, no Herdr attempt occurred.
                        // Preparing persists the proof needed for safe compensation.
                        r.status = RunStatus::Failed;
                        r.detail = format!(
                            "Ticket claim {}: {}",
                            if uncertain {
                                "outcome unknown; nothing launched; reconciling own claim"
                            } else {
                                "refused; nothing launched"
                            },
                            e.message
                        );
                    });
                    return self.recorded_run(&run.id);
                }
            }
        }
        // Persist the attempt boundary before any Herdr operation. A crash after
        // this point is uncertain, while an earlier crash is a definite non-launch.
        let starting = self.store.lock().unwrap().update_run(&run.id, |r| {
            r.source_stage = Some(crate::planning::SourceStage::Starting);
            r.detail = "Source confirmed; creating a Herdr tab".into();
        });
        let run = match starting {
            Ok(run) => run,
            Err(error) => return self.fail_before_source_launch(&run.id, error).await,
        };
        self.spawn_recorded(run.clone());
        Ok(run)
    }
    async fn fail_before_source_launch(&self, run_id: &str, error: anyhow::Error) -> Result<Run> {
        self.set(run_id, |run| {
            run.status = RunStatus::Failed;
            run.source_stage = Some(crate::planning::SourceStage::Preparing);
            run.no_herdr_launch_attempt = true;
            run.detail = format!("No Herdr attempt; nothing started: {error}");
        });
        self.release_failed_source(run_id).await;
        self.recorded_run(run_id)
    }

    async fn release_failed_source(&self, run_id: &str) -> ReleaseOutcome {
        let Ok(run) = self.recorded_run(run_id) else {
            return ReleaseOutcome::NotApplicable;
        };
        if run.status != RunStatus::Failed
            || run.source_stage == Some(crate::planning::SourceStage::Released)
        {
            return ReleaseOutcome::NotApplicable;
        }
        let (Some(token), Some(preview)) = (&run.source_request_id, &run.source_preview) else {
            return ReleaseOutcome::NotApplicable;
        };
        if let crate::planning::RunSource::Map {
            map_id,
            ticket,
            source,
            registration,
            ..
        } = &preview.source
        {
            if run.claim_abandoned {
                return ReleaseOutcome::NotApplicable;
            }
            let observation = self.observation_lock(map_id);
            let _observation = observation.lock().await;
            // Checked under the lock Archive takes, so a release never writes a frozen source.
            if run_map_archived(&self.store.lock().unwrap().data, &run) {
                return ReleaseOutcome::Retained {
                    message: "map is archived; Restore it to release this claim".into(),
                    permanent: false,
                };
            }
            match self
                .source_call(
                    source,
                    crate::planning::SourceOperation::Release {
                        checkout: source.checkout.clone(),
                        path: source.path.clone(),
                        ticket: *ticket,
                        token: token.clone(),
                    },
                )
                .await
            {
                Ok(reply) => {
                    let _ = self.store.lock().unwrap().observe_map(
                        map_id,
                        registration,
                        reply.snapshot.context("release returned no map"),
                    );
                    let _ = self.store.lock().unwrap().update_run(run_id, |r| {
                        r.no_herdr_launch_attempt =
                            r.proven_never_started() && !r.start_refused_before_input;
                        r.source_stage = Some(crate::planning::SourceStage::Released);
                        // A diagnostic from an earlier failed release is stale now.
                        r.detail = without_release_diagnostic(&r.detail);
                    });
                    return ReleaseOutcome::Released;
                }
                Err(e) => {
                    let original = without_release_diagnostic(&run.detail);
                    let detail = format!("{original}{RELEASE_DIAGNOSTIC}{}", e.message);
                    if detail != run.detail {
                        self.set(run_id, |r| r.detail = detail);
                    }
                    return ReleaseOutcome::Retained {
                        message: e.message.clone(),
                        permanent: release_error_is_permanent(&e),
                    };
                }
            }
        }
        ReleaseOutcome::NotApplicable
    }
}

const RELEASE_DIAGNOSTIC: &str = " Ticket claim retained because release could not be confirmed: ";

/// Drop a stale "claim retained" diagnostic (and the reconciling wording that
/// precedes the first release attempt) once a release has succeeded.
fn without_release_diagnostic(detail: &str) -> String {
    let base = detail
        .split_once(RELEASE_DIAGNOSTIC)
        .map_or(detail, |(s, _)| s);
    base.replace(
        "outcome unknown; nothing launched; reconciling own claim",
        "outcome unknown; nothing launched",
    )
}

/// What a failed-claim release attempt established.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReleaseOutcome {
    /// Not a failed Map run, already released, or the claim was abandoned.
    NotApplicable,
    Released,
    /// The claim is still held. `permanent` errors cannot succeed on retry.
    Retained {
        message: String,
        permanent: bool,
    },
}

/// A release that can never succeed: the run's spoke was replaced, the host is
/// gone from this hub's configuration, or the checkout or map no longer exists.
/// Everything else (link loss, timeouts, a busy source) is retried.
fn release_error_is_permanent(error: &HerdrError) -> bool {
    error.kind == "identity_mismatch"
        || error.message.starts_with("unknown host")
        || error.message.contains("project checkout is unavailable")
        || error.message.contains("project checkout unavailable")
        || error.message.contains("map source is unavailable")
}

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod tests {

    use super::maps::settle_sweep_task;
    use super::test_support::{failed_map_run, hub};
    use super::*;
    use crate::state::Priority;
    #[tokio::test]
    async fn local_agent_reports_cannot_supply_execution_host_file_observations() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let run = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let w = store.create_workstream(&p.id, "W").unwrap();
            store.create_run(&w.id, "claude", "/tmp", "none").unwrap()
        };
        let result = hub
            .handle(Request::ReportArtifact {
                declared_type: None,
                type_detection: None,
                run_id: run.id,
                report_id: "spoof".into(),
                reference: crate::artifacts::ArtifactReference::ExecutionFile {
                    host: "local".into(),
                    path: "/tmp/x".into(),
                    resolved_path: Some("/nonexistent/other".into()),
                    access: "Available (verified by Drover)".into(),
                },
                group: None,
                title: "Spoof".into(),
                handoff: false,
            })
            .await;
        assert!(
            matches!(result, Response::Err { .. }),
            "agent supplied an execution-host observation: {result:?}"
        );
        assert!(hub
            .store
            .lock()
            .unwrap()
            .data
            .artifact_data
            .artifacts
            .is_empty());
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
        Arc::get_mut(&mut h).unwrap().herdr =
            HerdrClient::new(executable.to_str().unwrap(), "none")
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
        Arc::get_mut(&mut h).unwrap().herdr =
            HerdrClient::new(executable.to_str().unwrap(), "none")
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
    async fn move_requests_reorder_within_a_bucket_and_overview_lists_by_rank() {
        use crate::state::Direction;
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (a, b, c, w1, w2) = {
            let mut s = hub.store.lock().unwrap();
            let a = s.create_project("A").unwrap().id;
            let b = s.create_project("B").unwrap().id;
            let c = s.create_project("C").unwrap().id;
            s.set_project_priority(&c, Priority::Now).unwrap();
            let w1 = s.create_workstream(&a, "w1").unwrap().id;
            let w2 = s.create_workstream(&a, "w2").unwrap().id;
            (a, b, c, w1, w2)
        };
        let names = |r: Response| match r {
            Response::Overview {
                projects,
                workstreams,
                ..
            } => (
                projects.into_iter().map(|p| p.name).collect::<Vec<_>>(),
                workstreams.into_iter().map(|w| w.name).collect::<Vec<_>>(),
            ),
            other => panic!("not an overview: {other:?}"),
        };
        let (projects, workstreams) = names(hub.handle(Request::Overview).await);
        assert_eq!(projects, ["C", "A", "B"]);
        assert_eq!(workstreams, ["w1", "w2"]);
        let moved = hub
            .handle(Request::MoveProject {
                project_id: b.clone(),
                direction: Direction::Up,
            })
            .await;
        assert!(matches!(moved, Response::Project { ok: true, .. }));
        let moved = hub
            .handle(Request::MoveWorkstream {
                workstream_id: w2,
                direction: Direction::Up,
            })
            .await;
        assert!(matches!(moved, Response::Workstream { ok: true, .. }));
        let (projects, workstreams) = names(hub.handle(Request::Overview).await);
        assert_eq!(projects, ["C", "B", "A"]);
        assert_eq!(workstreams, ["w2", "w1"]);
        // The edge is a no-op success; a stranger is an error.
        let edge = hub
            .handle(Request::MoveProject {
                project_id: c,
                direction: Direction::Up,
            })
            .await;
        assert!(matches!(edge, Response::Project { ok: true, .. }));
        let unknown = hub
            .handle(Request::MoveWorkstream {
                workstream_id: "missing".into(),
                direction: Direction::Down,
            })
            .await;
        assert!(matches!(unknown, Response::Err { ok: false, .. }));
        let _ = (a, w1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_slow_history_scan_does_not_block_live_owner_requests() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let ws = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            store.create_workstream(&p.id, "W").unwrap().id
        };
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let entered = Mutex::new(Some(entered));
        let blocked = gate.clone();
        hub.history_reader.lock().await.on_scan_for_test(move || {
            if let Some(entered) = entered.lock().unwrap().take() {
                entered.send(()).ok();
            }
            let (lock, notify) = &*blocked;
            drop(
                notify
                    .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(3), |released| {
                        !*released
                    })
                    .unwrap(),
            );
        });
        let started = std::time::Instant::now();
        let reading = hub.clone();
        let history = tokio::spawn(async move {
            reading
                .handle(Request::WorkstreamHistory {
                    workstream_id: ws,
                    cursor: None,
                    report_day: None,
                })
                .await
        });
        tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("history worker did not start")
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "history scan blocked the async runtime"
        );
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), hub.handle(Request::Overview))
                .await
                .unwrap(),
            Response::Overview { ok: true, .. }
        ));
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        assert!(matches!(
            history.await.unwrap(),
            Response::WorkstreamHistory { ok: true, .. }
        ));
    }

    #[tokio::test]
    async fn rejected_map_requests_do_not_retain_observation_locks_or_accept_ambiguous_ids() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        for n in 0..100 {
            assert!(hub.refresh_map(&format!("missing_{n}")).await.is_err());
            assert!(hub
                .register_map(
                    Some(format!("failed_{n}")),
                    "missing-project",
                    "local",
                    "map.md",
                    None
                )
                .await
                .is_err());
        }
        assert!(
            hub.source_observations.lock().unwrap().is_empty(),
            "refused map requests retained locks"
        );
        let project = {
            let mut s = hub.store.lock().unwrap();
            let p = s.create_project("P").unwrap();
            s.configure_project(
                &p.id,
                Some("local".into()),
                [("local".into(), dir.path().to_str().unwrap().into())].into(),
            )
            .unwrap();
            p.id
        };
        std::fs::create_dir(dir.path().join("issues")).unwrap();
        std::fs::write(dir.path().join("map.md"), "# Map\n").unwrap();
        assert!(hub
            .register_map(
                Some("ambiguous:id".into()),
                &project,
                "local",
                "map.md",
                None
            )
            .await
            .is_err());
        assert!(hub.store.lock().unwrap().data.planning.maps.is_empty());
    }

    #[tokio::test]
    async fn overlapping_map_observations_are_ordered_without_blocking_other_maps_or_controls() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (p, w) = {
            let mut s = hub.store.lock().unwrap();
            let p = s.create_project("P").unwrap();
            let w = s.create_workstream(&p.id, "W").unwrap();
            s.configure_project(
                &p.id,
                Some("local".into()),
                [("local".into(), dir.path().to_str().unwrap().into())].into(),
            )
            .unwrap();
            (p.id, w.id)
        };
        for name in ["first", "second"] {
            std::fs::create_dir_all(dir.path().join(name).join("issues")).unwrap();
            std::fs::write(dir.path().join(name).join("map.md"), "# Fixture\n").unwrap();
        }
        let first = hub
            .register_map(None, &p, "local", "first/map.md", Some(&w))
            .await
            .unwrap();
        let second = hub
            .register_map(None, &p, "local", "second/map.md", Some(&w))
            .await
            .unwrap();
        // Hold the same gate used by an in-flight source read through its observation.
        let gate = hub.observation_lock(&first.id);
        let in_flight = gate.lock().await;
        let old = crate::planning::execute_sync(crate::planning::SourceOperation::ReadMap {
            checkout: first.source.checkout.clone(),
            path: first.source.path.clone(),
        })
        .unwrap()
        .snapshot
        .unwrap();
        std::fs::write(
            dir.path().join("first/issues/01-ticket.md"),
            "# New ticket\nType: build\nStatus: open\n",
        )
        .unwrap();
        let task_hub = hub.clone();
        let id = first.id.clone();
        let mut queued = tokio::spawn(async move { task_hub.refresh_map(&id).await });
        assert!(
            tokio::time::timeout(Duration::from_millis(250), &mut queued)
                .await
                .is_err(),
            "refresh bypassed the held observation"
        );
        tokio::time::timeout(Duration::from_secs(1), hub.refresh_map(&second.id))
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), hub.handle(Request::Overview))
            .await
            .unwrap();
        tokio::time::timeout(
            Duration::from_secs(1),
            hub.handle(Request::SetProjectPriority {
                project_id: p,
                priority: Priority::Now,
            }),
        )
        .await
        .unwrap();
        hub.store
            .lock()
            .unwrap()
            .observe_map(&first.id, &first.source, Ok(old))
            .unwrap();
        drop(in_flight);
        let fresh = queued.await.unwrap().unwrap();
        assert!(fresh.unavailable.is_none());
        assert_eq!(fresh.snapshot.as_ref().unwrap().tickets.len(), 1);
        assert!(fresh.retired_numbers.is_empty());
        assert!(hub
            .refresh_map(&first.id)
            .await
            .unwrap()
            .unavailable
            .is_none());
    }

    #[tokio::test]
    async fn saved_answer_scan_shares_busy_snapshots_and_does_not_hold_owner_actions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        let calls = dir.path().join("calls");
        let release = dir.path().join("release");
        let entered = dir.path().join("entered");
        let mut hub = hub(dir.path());
        let mut panes = Vec::new();
        let mut first = String::new();
        {
            let mut s = hub.store.lock().unwrap();
            let p = s.create_project("P").unwrap();
            let w = s.create_workstream(&p.id, "W").unwrap();
            for n in 0..6 {
                let run = s.create_run(&w.id, "claude", "/tmp", "none").unwrap();
                if n == 0 {
                    first = run.id.clone();
                }
                s.update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.agent_session = Some(format!("s{n}"));
                    r.pane_id = Some(format!("p{n}"));
                    r.terminal_id = Some(format!("t{n}"));
                })
                .unwrap();
                let q = s.ask_question(&run.id, "Question", &[]).unwrap();
                s.answer_question(&q.id, "Answer").unwrap();
                s.data
                    .questions
                    .iter_mut()
                    .find(|q2| q2.id == q.id)
                    .unwrap()
                    .answered_ms = Some(0);
                if n >= 4 {
                    s.update_run(&run.id, |r| r.status = RunStatus::Failed)
                        .unwrap();
                }
                panes.push(serde_json::json!({"pane_id":format!("p{n}"),"terminal_id":format!("t{n}"),"agent":"claude","agent_session":format!("s{n}"),"agent_status":"working"}));
            }
        }
        std::fs::write(&bin,format!("#!/bin/sh\necho snapshot >> '{}'\ntouch '{}'\nfor i in $(seq 1 200); do [ -e '{}' ] && break; sleep 0.01; done\nprintf '%s\\n' '{}'\n",calls.display(),entered.display(),release.display(),serde_json::json!({"panes":panes}))).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");
        let worker = hub.clone();
        let task = tokio::spawn(async move {
            worker.wake_saved_answers().await;
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while !entered.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let action = tokio::time::timeout(
            Duration::from_millis(100),
            hub.decide_trust(&first, "expired-request", true),
        )
        .await;
        std::fs::write(&release, "").unwrap();
        task.await.unwrap();
        let count = std::fs::read_to_string(&calls).unwrap().lines().count();
        assert!(
            action.is_ok(),
            "busy wake scan held owner action; snapshot calls={count}"
        );
        assert!(action.unwrap().unwrap_err().to_string().contains("expired"));
        assert_eq!(
            count, 1,
            "busy and ineligible saved answers spawned redundant snapshots"
        );
        {
            let mut store = hub.store.lock().unwrap();
            let q = store.ask_question(&first, "Second question", &[]).unwrap();
            store.answer_question(&q.id, "Second answer").unwrap();
            store
                .data
                .questions
                .iter_mut()
                .find(|item| item.id == q.id)
                .unwrap()
                .answered_ms = Some(0);
        }
        panes[0]["agent_status"] = serde_json::json!("idle");
        std::fs::write(&bin,format!("#!/bin/sh\necho \"$3 $4\" >> '{}'\nif [ \"$3 $4\" = 'api snapshot' ]; then printf '%s\\n' '{}'; else echo '{{}}'; fi\n",calls.display(),serde_json::json!({"panes":panes}))).unwrap();
        hub.wake_saved_answers().await;
        assert_eq!(
            hub.store
                .lock()
                .unwrap()
                .data
                .questions
                .iter()
                .filter(|q| q.run_id == first && q.wake_outcome.is_some())
                .count(),
            1,
            "wake at most one saved question per run in one tick"
        );
        assert_eq!(
            std::fs::read_to_string(&calls)
                .unwrap()
                .matches("agent prompt")
                .count(),
            1
        );
    }

    #[test]
    fn a_refused_resume_fails_without_the_never_started_proof() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        let project = store.create_project("P").unwrap();
        let workstream = store.create_workstream(&project.id, "W").unwrap();
        let mut run = store
            .create_run(&workstream.id, "claude", "/tmp", "none")
            .unwrap();
        record_line_limit_refusal(&mut run, true, "canonical mode");
        assert_eq!(run.status, RunStatus::Failed);
        assert!(run.detail.starts_with("Resume refused"));
        assert!(!run.start_refused_before_input && !run.proven_never_started());
        record_line_limit_refusal(&mut run, false, "canonical mode");
        assert!(run.start_refused_before_input && run.proven_never_started());
    }

    #[tokio::test]
    async fn a_failed_attention_save_is_still_reflected_in_the_view() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let run = {
            let mut store = hub.store.lock().unwrap();
            let p = store.create_project("P").unwrap();
            let w = store.create_workstream(&p.id, "W").unwrap();
            let r = store.create_run(&w.id, "claude", "/tmp", "none").unwrap();
            store
                .update_run(&r.id, |r| {
                    r.launch_prompt_outcome = Some(InputOutcome::DeliveryUnknown)
                })
                .unwrap()
        };
        // A directory where the temp file belongs fails the write for every
        // uid, root included (chmod is ignored by root).
        std::fs::create_dir(dir.path().join("state.json.tmp")).unwrap();
        let view = hub.view(run, &Ok(Vec::new())).await;
        assert!(
            view.run.attention_since_ms.is_some(),
            "attention state must not depend on a successful save"
        );
    }

    #[tokio::test]
    async fn background_attention_stays_in_the_queue_when_saving_fails() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("herdr");
        let frame = serde_json::json!({"panes": [{
            "pane_id": "w1:p1",
            "terminal_id": "recorded",
            "agent": "claude",
            "agent_session": "recorded-session",
            "agent_status": "blocked",
        }]});
        std::fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' '{frame}'\n")).unwrap();
        let mut hub = hub(dir.path());
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&script, "none");
        let (older, newer) = {
            let mut store = hub.store.lock().unwrap();
            let project = store.create_project("Queue").unwrap();
            let workstream = store.create_workstream(&project.id, "Runs").unwrap();
            let older = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            store
                .update_run(&older.id, |run| {
                    run.status = RunStatus::Running;
                    run.pane_id = Some("w1:p1".into());
                    run.terminal_id = Some("recorded".into());
                    run.agent_session = Some("recorded-session".into());
                    run.created_ms = 1;
                })
                .unwrap();
            let newer = store
                .create_run(&workstream.id, "claude", "/tmp", "none")
                .unwrap();
            (older.id, newer.id)
        };
        let fetch = |attention| {
            hub.handle(Request::RunSummariesV1 {
                cursor: None,
                limit: Some(1),
                filter: crate::run_list::RunFilter {
                    attention,
                    ..Default::default()
                },
            })
        };
        let Response::RunSummariesV1 { runs, .. } = Box::pin(fetch(false)).await else {
            panic!("missing recent page");
        };
        assert_eq!(runs[0].id, newer);
        let previous = std::fs::read(dir.path().join("state.json")).unwrap();
        std::fs::create_dir(dir.path().join("state.json.tmp")).unwrap();
        let snapshot = hub.host_panes(LOCAL_HOST).await;
        assert!(snapshot.is_ok());
        hub.record_attention_observation(LOCAL_HOST, &snapshot);
        let since = hub
            .recorded_run(&older)
            .unwrap()
            .attention_since_ms
            .expect("background observation retains queue age before a detail read");
        tokio::time::sleep(Duration::from_millis(5)).await;
        hub.record_attention_observation(LOCAL_HOST, &snapshot);
        let Response::RunSummariesV1 { runs, .. } = Box::pin(fetch(true)).await else {
            panic!("missing attention page");
        };
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, older);
        assert_eq!(runs[0].attention_since_ms, Some(since));
        assert_eq!(
            std::fs::read(dir.path().join("state.json")).unwrap(),
            previous
        );
    }

    #[tokio::test]
    async fn never_started_archive_waits_for_the_ticket_claim_release() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let id = failed_map_run(&hub, "offline-host");
        let error = hub.archive_run(&id, false).await.unwrap_err().to_string();
        assert!(error.contains("claim"), "{error}");
        assert!(hub.recorded_run(&id).unwrap().archived_ms.is_none());
    }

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

    #[tokio::test]
    async fn a_permanently_unreleasable_claim_is_abandoned_only_by_an_explicit_owner_archive() {
        // F2b #2: a dropped host (or replaced spoke, or deleted checkout) can
        // never confirm the release; the owner must still be able to archive.
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let id = failed_map_run(&hub, "offline-host");
        let error = hub.archive_run(&id, false).await.unwrap_err().to_string();
        assert!(error.contains("cannot be released"), "{error}");
        assert!(error.contains("Archive anyway"), "{error}");
        assert!(hub.recorded_run(&id).unwrap().archived_ms.is_none());
        let run = hub.archive_run(&id, true).await.unwrap();
        assert!(run.archived_ms.is_some());
        assert!(run.claim_abandoned);
        assert!(!run.source_release_pending());
        assert!(
            run.detail.contains("Claim abandoned by owner"),
            "{}",
            run.detail
        );
        assert!(run.detail.contains("unknown host"), "{}", run.detail);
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
        let failed =
            format!("Ticket claim refused; nothing launched: x{RELEASE_DIAGNOSTIC}link lost");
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

    #[tokio::test]
    async fn the_release_sweep_selects_only_runs_with_a_claim_to_release() {
        // F2b #13: a failed Document run can never be released; stop re-listing it.
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let map_run = failed_map_run(&hub, "local");
        let document_run = {
            let mut store = hub.store.lock().unwrap();
            let ws = store.data.workstreams[0].id.clone();
            let run = store.create_run(&ws, "claude", "/tmp", "none").unwrap();
            let preview = store
                .data
                .runs
                .iter()
                .find(|r| r.id == map_run)
                .unwrap()
                .source_preview
                .clone()
                .map(|mut p| {
                    p.source = crate::planning::RunSource::Document {
                        artifact_id: "a".into(),
                        attachment_id: "b".into(),
                        attachment_revision: 1,
                        reference: crate::planning::DocumentReference::Url {
                            url: "https://example.com/d".into(),
                        },
                    };
                    p
                });
            store
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Failed;
                    r.source_stage = Some(crate::planning::SourceStage::Claimed);
                    r.source_request_id = Some("doc-token".into());
                    r.source_preview = preview;
                })
                .unwrap()
                .id
        };
        let work = hub.source_sweep_work(SourceSweep::ReleaseClaims);
        let selected: Vec<&String> = work.values().flatten().collect();
        assert!(selected.contains(&&map_run), "{work:?}");
        assert!(!selected.contains(&&document_run), "{work:?}");
    }

    #[tokio::test]
    async fn a_panicking_host_task_does_not_end_the_sweeper_or_stall_its_host() {
        // F2b #9.
        let mut tasks = tokio::task::JoinSet::new();
        let mut hosts = HashMap::new();
        let mut active: HashSet<String> = ["bad".to_string(), "good".to_string()].into();
        let bad = tasks.spawn(async { panic!("injected host failure") });
        hosts.insert(bad.id(), "bad".to_string());
        let good = tasks.spawn(async { "good".to_string() });
        hosts.insert(good.id(), "good".to_string());
        while let Some(result) = tasks.join_next_with_id().await {
            settle_sweep_task(result, &mut hosts, &mut active);
        }
        assert!(active.is_empty(), "{active:?}");
        assert!(hosts.is_empty());
    }
    #[tokio::test]
    async fn cancelled_pane_observer_leaves_waiters_a_fresh_snapshot() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        let started = dir.path().join("started");
        std::fs::write(&bin, format!(
            "#!/bin/sh\nif [ ! -f '{0}' ]; then touch '{0}'; exec sleep 10; fi\nprintf '%s\n' '{{\"panes\":[]}}'\n",
            started.display()
        )).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut hub = hub(dir.path());
        Arc::get_mut(&mut hub).unwrap().herdr = HerdrClient::fixture_script(&bin, "none");

        let leader = tokio::spawn({
            let hub = hub.clone();
            async move { hub.handle(Request::Panes).await }
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let mut waiting = std::pin::pin!(hub.handle(Request::Panes));
        std::future::poll_fn(|cx| {
            assert!(std::future::Future::poll(waiting.as_mut(), cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        leader.abort();
        assert!(matches!(leader.await, Err(error) if error.is_cancelled()));
        let response = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap();
        assert!(matches!(
            response,
            Response::Panes {
                panes: Some(_),
                error: None,
                outage: None,
                ..
            }
        ));
    }
}
