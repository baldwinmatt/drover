use super::*;

#[cfg(test)]
mod tests;

impl Hub {
    pub(super) async fn wayfinder_preview(
        &self,
        map: &str,
        ticket: u32,
    ) -> Result<crate::planning::SourcePreview> {
        let map_id = crate::planning::resolve_command_map(&self.store.lock().unwrap().data, map)?;
        let request = crate::planning::SourceRequest::Map { map_id, ticket };
        self.source_preview(&request, &crate::planning::SourceOptions::default())
            .await
    }
    pub(super) async fn source_preview(
        &self,
        request: &crate::planning::SourceRequest,
        options: &crate::planning::SourceOptions,
    ) -> Result<crate::planning::SourcePreview> {
        if let crate::planning::SourceRequest::Map { map_id, .. }
        | crate::planning::SourceRequest::Commander { map_id } = request
        {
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
    pub(super) async fn source_batch_preview(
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
    pub(super) async fn rederive_batch_row(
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
    pub(super) fn recover_unstarted_sources(&self) {
        let candidates: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .filter(|r| {
                // Only Drover's own record changes here, never the map, so an
                // archived run recovers too.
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
    pub(super) async fn launch_source(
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
    pub(super) async fn fail_before_source_launch(
        &self,
        run_id: &str,
        error: anyhow::Error,
    ) -> Result<Run> {
        self.set(run_id, |run| {
            run.status = RunStatus::Failed;
            run.source_stage = Some(crate::planning::SourceStage::Preparing);
            run.no_herdr_launch_attempt = true;
            run.detail = format!("No Herdr attempt; nothing started: {error}");
        });
        self.release_failed_source(run_id).await;
        self.recorded_run(run_id)
    }

    pub(super) async fn release_failed_source(&self, run_id: &str) -> ReleaseOutcome {
        let Ok(run) = self.recorded_run(run_id) else {
            return ReleaseOutcome::NotApplicable;
        };
        // An archived run keeps its claim: Archive never leads to a map edit.
        if run.status != RunStatus::Failed
            || run.archived_ms.is_some()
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

pub(super) const RELEASE_DIAGNOSTIC: &str =
    " Ticket claim retained because release could not be confirmed: ";

/// Drop a stale "claim retained" diagnostic (and the reconciling wording that
/// precedes the first release attempt) once a release has succeeded.
pub(super) fn without_release_diagnostic(detail: &str) -> String {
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
pub(super) enum ReleaseOutcome {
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
pub(super) fn release_error_is_permanent(error: &HerdrError) -> bool {
    error.kind == "identity_mismatch"
        || error.message.starts_with("unknown host")
        || error.message.contains("project checkout is unavailable")
        || error.message.contains("project checkout unavailable")
        || error.message.contains("map source is unavailable")
}
