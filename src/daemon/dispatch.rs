use super::*;

#[cfg(test)]
mod tests;

/// Builds a request's future off the caller's stack frame. A debug build gives
/// every match arm's future its own slot in `dispatch` and `handle`, which
/// overflows a test thread, so their `Hub` calls go through here.
/// `Box::pin(self.method())` would still build the future in the caller first.
fn on_heap<F: std::future::Future>(call: impl FnOnce() -> F) -> std::pin::Pin<Box<F>> {
    Box::pin(call())
}

impl Hub {
    /// Authentication admission precedes every mutation launch family. Durable
    /// receipts are resolved by dispatch before any new probe or confirmation.
    pub(super) async fn handle(self: &Arc<Self>, req: Request) -> Response {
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
                let expected = match on_heap(|| self.wayfinder_preview(&map, ticket)).await {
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
                    let result = on_heap(|| self.dispatch(original, Some(pending.2))).await;
                    return self.finish_authentication(&confirmation_id, result);
                }
                Err(e) => return self.finish_authentication(&confirmation_id, error(e)),
            };
            let observed = match on_heap(|| {
                self.authentication_observation(&settings, Some(&original), false)
            })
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
            let result = on_heap(|| self.dispatch_admitted(original, settings, observed)).await;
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
            let observation =
                match on_heap(|| self.authentication_observation(&settings, Some(&req), false))
                    .await
                {
                    Ok(v) => v,
                    Err(e) => return error(e),
                };
            if let Some(refusal) = observation.launch_incompatibility() {
                return error(anyhow::anyhow!(refusal));
            }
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
            // A signed-in CLI with a usable executable on the captured PATH launches
            // at once. Anything inconclusive, or an executable found outside that
            // PATH, still waits for an explicit Launch anyway.
            if observation.status == crate::cli_auth::Status::SignedIn
                && !observation.alternative
                && observation.fresh(crate::state::now_ms())
            {
                return on_heap(|| self.dispatch_admitted(req, settings, observation)).await;
            }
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
        on_heap(|| self.dispatch(req, None)).await
    }

    /// Grants this launch's one-use admission and dispatches it, for a launch the
    /// owner confirmed or one whose CLI is signed in.
    async fn dispatch_admitted(
        self: &Arc<Self>,
        req: Request,
        settings: crate::workflow::EffectiveLaunch,
        observed: crate::cli_auth::Observation,
    ) -> Response {
        let Some(scope) = Self::authentication_scope(&req) else {
            return Response::Err {
                ok: false,
                error: "Invalid launch admission scope".into(),
            };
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
        ADMISSION_TOKEN
            .scope(token, on_heap(|| self.dispatch(req, Some(settings))))
            .await
    }

    /// Summarise the ledger off the store lock, without the entries the owner
    /// hid. `summarize` gets the events, the unreadable-line count and whether
    /// the ledger exists.
    async fn summarize_ledger<T: Send + 'static>(
        &self,
        summarize: impl FnOnce(&[crate::ledger::LedgerEvent], usize, bool) -> T + Send + 'static,
    ) -> Result<T> {
        let (path, deleted) = {
            let store = self.store.lock().unwrap();
            (store.ledger_path(), store.history_deletions())
        };
        tokio::task::spawn_blocking(move || {
            Ok(match crate::ledger::read_if_present(&path)? {
                Some(mut ledger) => {
                    ledger.events.retain(|e| !deleted.contains(&e.id));
                    summarize(&ledger.events, ledger.skipped_records, true)
                }
                None => summarize(&[], 0, false),
            })
        })
        .await
        .map_err(|_| anyhow::anyhow!("ledger summary worker unavailable"))?
    }

    pub(super) async fn dispatch(
        self: &Arc<Self>,
        mut req: Request,
        authenticated_settings: Option<crate::workflow::EffectiveLaunch>,
    ) -> Response {
        let err = |e: anyhow::Error| Response::Err {
            ok: false,
            error: e.to_string(),
        };
        let reporting_run = on_heap(|| self.follow_replacement(&mut req)).await;
        if let Some(id) = &reporting_run {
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
                match on_heap(|| self.authentication_status(&host_id, force)).await {
                    Ok(authentication) => Response::AuthenticationStatus {
                        ok: true,
                        authentication,
                    },
                    Err(e) => err(e),
                }
            }
            Request::CheckDirectory { host_id, path } => {
                let exists = async {
                    // A relative path would resolve against the hub's own directory.
                    anyhow::ensure!(
                        crate::checkout_dir::is_checkout_path(&path),
                        "provide an absolute path"
                    );
                    self.herdr_for(&host_id)?
                        .directory_exists(&path)
                        .await
                        .map_err(|e| anyhow::anyhow!(e.message))
                };
                match exists.await {
                    Ok(exists) => Response::Directory { ok: true, exists },
                    Err(e) => err(e),
                }
            }
            Request::CreateDirectory {
                host_id,
                path,
                git_init,
            } => {
                let created = async {
                    self.herdr_for(&host_id)?
                        .create_directory(&path, git_init)
                        .await
                        .map_err(|e| anyhow::anyhow!(e.message))
                };
                match created.await {
                    Ok(()) => Response::Directory {
                        ok: true,
                        exists: true,
                    },
                    Err(e) => err(e),
                }
            }
            Request::Diagnostics { host_id } => {
                match on_heap(|| self.diagnostics_with_timeout(&host_id, Duration::from_secs(30)))
                    .await
                {
                    Ok(diagnostics) => Response::Diagnostics {
                        ok: true,
                        diagnostics,
                    },
                    Err(error) => err(error),
                }
            }
            Request::Continuations { run_id } => {
                match on_heap(|| self.observe_run(&run_id)).await {
                    Ok((run, _)) => {
                        let absence = on_heap(|| self.verify_archive_absence(&run))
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
                match on_heap(|| self.continuation_preview(&run_id, action)).await {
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
            } => match on_heap(|| self.continue_run(&request_id, &expected)).await {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::ContinuationStatus { request_id } => {
                match on_heap(|| self.continuation_status(&request_id)).await {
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
            } => match on_heap(|| {
                self.register_map(map_id, &project_id, &host, &path, workstream_id.as_deref())
            })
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
                    Ok(released) => match on_heap(|| self.refresh_map(&map_id)).await {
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
            Request::RefreshMap { map_id } => match on_heap(|| self.refresh_map(&map_id)).await {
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
            } => match on_heap(|| self.apply_map_lifecycle(&map_id, action, registration_revision))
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
                match on_heap(|| {
                    self.prepare_map_decision(
                        &map_id,
                        ticket,
                        authority,
                        revision,
                        &request_id,
                        &answer,
                    )
                })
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
            } => match on_heap(|| self.map_decision_status(&map_id, ticket, &request_id)).await {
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
            } => match on_heap(|| {
                self.resolve_map_decision(&map_id, ticket, authority, revision, request_id, answer)
            })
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
                match on_heap(|| self.source_preview(&request, &options)).await {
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
            } => match on_heap(|| self.source_batch_preview(&map_id, tickets, options)).await {
                Ok(batch_preview) => Response::SourceBatchPreview {
                    ok: true,
                    batch_preview,
                },
                Err(e) => err(e),
            },
            Request::RederiveBatchRow {
                expected,
                ticket_digest,
            } => match on_heap(|| self.rederive_batch_row(&expected, &ticket_digest)).await {
                Ok(source_preview) => Response::SourcePreview {
                    ok: true,
                    source_preview,
                },
                Err(e) => err(e),
            },
            Request::LaunchSource {
                request_id,
                expected,
            } => match on_heap(|| self.launch_source(&request_id, &expected)).await {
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
                    Some(reference) => {
                        match on_heap(|| self.prepare_artifact(reference, group)).await {
                            Ok(prepared) => Some(prepared),
                            Err(e) => return err(e),
                        }
                    }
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
            } => match on_heap(|| self.artifact_map_location(&artifact_id, &project_id)).await {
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
            } => match on_heap(|| {
                self.register_artifact_map(&artifact_id, &project_id, &checkout, &path)
            })
            .await
            {
                Ok(map) => Response::Map { ok: true, map },
                Err(e) => err(e),
            },
            Request::OpenMarkview {
                artifact_id,
                review,
            } => match on_heap(|| self.open_markview(&artifact_id, review)).await {
                Ok((session, reused)) => Response::MarkviewSession {
                    ok: true,
                    url: session.url(),
                    session: session.public(),
                    reused,
                },
                Err(e) => err(anyhow::anyhow!("{e:#}")),
            },
            Request::StopMarkview { session_id } => {
                match on_heap(|| self.stop_markview(&session_id)).await {
                    Ok(()) => Response::Done { ok: true },
                    Err(e) => err(anyhow::anyhow!("{e:#}")),
                }
            }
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
            Request::SendMessage {
                run_id,
                to_run,
                request_id,
                text,
            } => match on_heap(|| self.send_message(&run_id, &to_run, &request_id, &text)).await {
                Ok(message) => Response::Message { ok: true, message },
                Err(e) => err(e),
            },
            Request::Wait {
                run_id,
                target,
                deadline_seconds,
            } => {
                match on_heap(|| self.register_wait(&run_id, target, deadline_seconds, None)).await
                {
                    Ok(wait) => Response::Wait { ok: true, wait },
                    Err(e) => err(e),
                }
            }
            Request::CancelWait { run_id, wait_id } => {
                let cancelled = self.store.lock().unwrap().cancel_wait(&run_id, &wait_id);
                match cancelled {
                    Ok(wait) => Response::Wait { ok: true, wait },
                    Err(e) => err(e),
                }
            }
            Request::Work {
                run_id,
                repository,
                branch,
                pull_request,
                intent,
            } => match on_heap(|| {
                self.work(
                    &run_id,
                    &repository,
                    branch.as_deref(),
                    pull_request,
                    intent,
                )
            })
            .await
            {
                Ok(work) => Response::Work { ok: true, work },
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
                            Ok(source) => on_heap(|| {
                                self.source_call(
                                    &source,
                                    crate::planning::SourceOperation::InspectArtifact {
                                        path: path.clone(),
                                    },
                                )
                            })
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
                let prepared = match on_heap(|| self.prepare_artifact(reference, group)).await {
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
            Request::CountWatchForNeedsYou {
                project_id,
                repository,
                counted,
            } => {
                match self.store.lock().unwrap().count_watch_for_needs_you(
                    &project_id,
                    &repository,
                    counted,
                ) {
                    Ok(()) => Response::Done { ok: true },
                    Err(e) => err(e),
                }
            }
            Request::RefreshGitHub => {
                if !self.github_press_allowed() {
                    return self.artifact_response();
                }
                match on_heap(|| self.refresh_github()).await {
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
            Request::Outcomes { since_ms, until_ms } => {
                let summary = on_heap(|| {
                    self.summarize_ledger(move |events, skipped, exists| {
                        crate::outcomes::summarize(events, skipped, exists, since_ms, until_ms)
                    })
                });
                match summary.await {
                    Ok(outcomes) => Response::Outcomes { ok: true, outcomes },
                    Err(e) => err(e),
                }
            }
            Request::MapGates { map_id } => {
                let summary = on_heap(|| {
                    self.summarize_ledger(move |events, skipped, exists| {
                        crate::ticket_gates::summarize(events, skipped, exists, &map_id)
                    })
                });
                match summary.await {
                    Ok(gates) => Response::MapGates { ok: true, gates },
                    Err(e) => err(e),
                }
            }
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
                    Ok(preview) => match on_heap(|| self.verify_workflow_host(&preview)).await {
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
                        if let Err(e) = on_heap(|| self.verify_workflow_host(&settings)).await {
                            return err(e);
                        }
                        let cwd = settings.cwd.clone();
                        let cli = settings.cli.clone();
                        let host = settings.host.clone();
                        let agent_kind = settings.agent_kind;
                        match on_heap(|| {
                            self.launch_configured(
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
                        })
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
            Request::CreateProject { name, slug, setup } => {
                match self.store.lock().unwrap().create_project_with_setup(
                    &name,
                    slug.as_deref(),
                    setup,
                ) {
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
            } => match on_heap(|| self.decide_trust(&run_id, &request_id, allow)).await {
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
                    if let Err(error) = on_heap(|| self.preflight_remote_direct(host, &cwd)).await {
                        return err(error);
                    }
                }
                match on_heap(|| {
                    self.launch_configured(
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
                })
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
                match on_heap(|| self.save_settings(revision, config)).await {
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
                    Some(l) => match on_heap(|| l.rebind(&spoke_id)).await {
                        Ok(()) => Response::Hosts {
                            ok: true,
                            hosts: self.host_views(),
                        },
                        Err(e) => err(e),
                    },
                    None => err(anyhow::anyhow!("unknown host {host_id}")),
                }
            }
            Request::PreviewDeletion { target } => {
                match on_heap(|| self.preview_deletion(&target)).await {
                    Ok(deletion_preview) => Response::DeletionPreview {
                        ok: true,
                        deletion_preview,
                    },
                    Err(e) => self.deletion_error(e, &target),
                }
            }
            Request::DeleteRecords {
                expected,
                confirmation,
            } => match on_heap(|| self.delete_records(&expected, &confirmation)).await {
                Ok(()) => Response::Done { ok: true },
                Err(e) => self.deletion_error(e, &expected.target),
            },
            Request::SetScopeArchived {
                scope,
                archived,
                acknowledged,
            } => match on_heap(|| self.set_scope_archived_with(&scope, archived, &acknowledged))
                .await
            {
                Ok(archive::ScopeOutcome::Done) => Response::Done { ok: true },
                Ok(archive::ScopeOutcome::NeedsAcknowledgement(warnings)) => {
                    archive_warnings(warnings)
                }
                Err(e) => err(e),
            },
            Request::ObserveMcpClient { .. } | Request::ResolveStandingClient { .. } => {
                err(anyhow::anyhow!(
                    "Native client metadata requires its authenticated local bridge connection"
                ))
            }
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
            } => match on_heap(|| self.confirm_control_running(&run_id, &request_id, expected))
                .await
            {
                Ok(controls) => Response::RunControls { ok: true, controls },
                Err(e) => err(e),
            },
            Request::RunControls { run_id } => match on_heap(|| self.run_controls(&run_id)).await {
                Ok(controls) => Response::RunControls { ok: true, controls },
                Err(e) => err(e),
            },
            Request::KeepAutoCloseOpen {
                run_id,
                expected_started_ms,
            } => match on_heap(|| self.keep_auto_close_open(&run_id, expected_started_ms)).await {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::CloseAutoCloseNow {
                run_id,
                expected_started_ms,
            } => match on_heap(|| self.auto_close_execute(&run_id, expected_started_ms)).await {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::ControlRun {
                run_id,
                request_id,
                action,
                expected,
            } => match on_heap(|| self.control_run(&run_id, &request_id, action, expected)).await {
                Ok(controls) => Response::RunControls { ok: true, controls },
                Err(e) => err(e),
            },
            Request::ArchiveRun {
                run_id,
                acknowledged,
            } => match on_heap(|| self.archive_run(&run_id, &acknowledged)).await {
                Ok(archive::ArchiveOutcome::Archived(run)) => Response::Run {
                    ok: true,
                    run: *run,
                },
                Ok(archive::ArchiveOutcome::NeedsAcknowledgement(warnings)) => {
                    archive_warnings(warnings)
                }
                Err(e) => err(e),
            },
            Request::ArchivableRunsV1 { search } => {
                let store = self.store.lock().unwrap();
                let matching = crate::run_list::search_matches(&store.data, search.as_deref());
                let unarchived = crate::run_list::RunFilter {
                    unarchived: true,
                    ..Default::default()
                };
                Response::ArchivableRunsV1 {
                    ok: true,
                    run_ids: store
                        .data
                        .runs
                        .iter()
                        .filter(|r| unarchived.matches(r))
                        .filter(|r| {
                            matching
                                .as_ref()
                                .is_none_or(|ids| ids.contains(r.id.as_str()))
                        })
                        .map(|r| r.id.clone())
                        .collect(),
                }
            }
            Request::PreviewArchiveRuns { run_ids } => {
                match on_heap(|| self.preview_archive_runs(&run_ids)).await {
                    Ok(runs) => Response::ArchivePreview { ok: true, runs },
                    Err(e) => err(e),
                }
            }
            Request::ArchiveRuns { runs } => match on_heap(|| self.archive_runs(&runs)).await {
                Ok(results) => Response::ArchiveResults { ok: true, results },
                Err(e) => err(e),
            },
            Request::RestoreRun { run_id } => match self
                .store
                .lock()
                .unwrap()
                .set_run_archived(&run_id, false, None)
            {
                Ok(run) => Response::Run { ok: true, run },
                Err(e) => err(e),
            },
            Request::NameRun {
                run_id,
                agent_kind,
                custom_name,
            } => {
                let named = self.store.lock().unwrap().name_run(
                    &run_id,
                    agent_kind,
                    custom_name.as_deref(),
                );
                match named {
                    Ok(run) => {
                        // Cosmetic, so the reply never waits for Herdr or a spoke.
                        let hub = Arc::clone(self);
                        tokio::spawn(async move { hub.rename_tab_for_owner(&run_id).await });
                        Response::Run { ok: true, run }
                    }
                    Err(e) => err(e),
                }
            }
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
                                    || r.open_blocker().is_some()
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
                    let search_matches =
                        crate::run_list::search_matches(&store.data, filter.search.as_deref());
                    let sort_values = filter
                        .sort
                        .map(|column| crate::run_list::sort_values(&store.data, column));
                    let page = crate::run_list::select(
                        &store.data.runs,
                        cursor.as_deref(),
                        limit,
                        &filter,
                        search_matches.as_ref(),
                        filter.attention.then_some(&attention_ids),
                        sort_values.as_ref(),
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
                                snapshots
                                    .insert(host.clone(), on_heap(|| self.host_panes(&host)).await);
                            }
                            summaries
                                .push(on_heap(|| self.view(run, &snapshots[&host])).await.into());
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
                    let panes = on_heap(|| self.host_panes(&run.host)).await;
                    Response::RunSummaryV1 {
                        ok: true,
                        version: 1,
                        run: on_heap(|| self.view(run, &panes)).await.into(),
                    }
                }
                Err(e) => err(e),
            },
            Request::RunDetailV1 { run_id } => match self.recorded_run(&run_id) {
                Ok(mut run) => {
                    let mut panes = on_heap(|| self.host_panes(&run.host)).await;
                    // Reread here so the send control below can judge the panes the view does.
                    if let Some(reread) = on_heap(|| self.reread_if_rebound(&mut run)).await {
                        panes = reread;
                    }
                    let mut view = on_heap(|| self.view(run, &panes)).await;
                    view.owner_prompts = self.store.lock().unwrap().deliveries_for(&run_id);
                    view.send_control = Some(Box::new(self.prompt_gate(&view.run, &panes)));
                    Response::RunView {
                        ok: true,
                        run: view,
                    }
                }
                Err(e) => err(e),
            },
            Request::OwnerPrompts { run_id } => match on_heap(|| self.owner_prompts(&run_id)).await
            {
                Ok(response) => response,
                Err(e) => err(e),
            },
            Request::QueueOwnerPrompt {
                run_id,
                request_id,
                content,
            } => match on_heap(|| self.queue_owner_prompt(&run_id, &request_id, &content)).await {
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
                    Ok(_) => match on_heap(|| self.owner_prompts(&run_id)).await {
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
                    Ok(_) => match on_heap(|| self.owner_prompts(&run_id)).await {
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
                match on_heap(|| self.adopt(&workstream_id, &pane_id, kind)).await {
                    Ok(run) => Response::Run { ok: true, run },
                    Err(e) => err(e),
                }
            }
            Request::FocusRun { run_id } => match on_heap(|| self.focus(&run_id)).await {
                Ok(v) => Response::RunView { ok: true, run: v },
                Err(e) => err(e),
            },
            Request::ReadScreen { run_id } => match on_heap(|| self.read_screen(&run_id)).await {
                Ok((screen, identity)) => Response::Screen {
                    ok: true,
                    screen,
                    identity,
                },
                Err(e) => err(e),
            },
            Request::SendPaneInput {
                run_id,
                identity,
                text,
                keys,
            } => match on_heap(|| self.send_pane_input(&run_id, &identity, &text, &keys)).await {
                Ok(()) => Response::Done { ok: true },
                Err(e) => err(e),
            },
            Request::ReportStatus {
                run_id,
                message,
                completed,
                completion_outcome,
                ticket_gate,
                parts,
            } => {
                on_heap(|| self.capture_reporting_session(&run_id)).await;
                match self.store.lock().unwrap().report_status_with_gate(
                    &run_id,
                    &message,
                    completed,
                    completion_outcome,
                    ticket_gate,
                    parts,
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
                on_heap(|| self.capture_reporting_session(&run_id)).await;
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
                on_heap(|| self.capture_reporting_session(&run_id)).await;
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
            Request::Withdraw { run_id, target } => {
                let result = self
                    .store
                    .lock()
                    .unwrap()
                    .withdraw_questions(&run_id, &target);
                match result {
                    Ok(questions) => {
                        self.answered.notify_waiters();
                        Response::Questions {
                            ok: true,
                            batches: Vec::new(),
                            questions,
                        }
                    }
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
            } => match on_heap(|| {
                self.wait_answer(&run_id, &question_id, Duration::from_millis(wait_ms))
            })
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
                match on_heap(|| self.dismiss_question(&question_id)).await {
                    Ok(question) => Response::Question { ok: true, question },
                    Err(e) => err(e),
                }
            }
            Request::DismissQuestionBatch { batch_id } => {
                match on_heap(|| self.dismiss_question_batch(&batch_id)).await {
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
                let snapshot = match on_heap(|| self.observe_local_host()).await {
                    Ok(snapshot) => snapshot,
                    Err(e) => return err(e),
                };
                let (panes, error) = match snapshot {
                    Ok(p) => (Some(p), None),
                    Err(e) => (None, Some(e)),
                };
                let store = self.store.lock().unwrap();
                let outage = store.data.host_outages.get(&self.herdr.session).cloned();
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

/// Archive stopped for the owner: nothing changed, these warnings need confirming.
fn archive_warnings(warnings: Vec<crate::lifecycle::ArchiveWarning>) -> Response {
    Response::ArchiveWarnings {
        ok: false,
        error: "Confirm the listed warnings to archive".into(),
        warnings,
    }
}
