use super::*;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub(super) enum SourceSweep {
    RefreshMaps,
    ReleaseClaims,
}

struct LocalMapRead {
    active: Arc<Mutex<HashSet<String>>>,
    map_id: String,
}

impl Drop for LocalMapRead {
    fn drop(&mut self) {
        self.active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.map_id);
    }
}

/// An archived map's source is frozen: nothing writes it until Restore.
pub(super) fn run_map_archived(data: &crate::state::StateData, run: &Run) -> bool {
    matches!(
        run.source_preview.as_ref().map(|p| &p.source),
        Some(crate::planning::RunSource::Map { map_id, .. })
            if data.planning.maps.iter().any(|m| m.id == *map_id && m.archive.is_some())
    )
}

pub(super) type MapObservationLocks = Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>;

pub(super) struct MapObservation<'a> {
    locks: &'a MapObservationLocks,
    id: &'a str,
    gate: Option<Arc<tokio::sync::Mutex<()>>>,
}

impl MapObservation<'_> {
    pub(super) async fn lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.gate.as_ref().unwrap().lock().await
    }
}

impl Drop for MapObservation<'_> {
    fn drop(&mut self) {
        let mut locks = self.locks.lock().unwrap_or_else(|error| error.into_inner());
        // Release this reference while the registry is locked so concurrent
        // drops can reliably identify the last user.
        drop(self.gate.take());
        if locks
            .get(self.id)
            .is_some_and(|gate| Arc::strong_count(gate) == 1)
        {
            locks.remove(self.id);
        }
    }
}

impl Hub {
    pub(super) fn source_binding(
        &self,
        host: &str,
        checkout: String,
        path: String,
    ) -> Result<crate::planning::MapSource> {
        self.ensure_host_connected(host, "source execution host is unavailable")?;
        let endpoint = self.herdr_for(host)?;
        let spoke_id = match &endpoint {
            Herdr::Local(_) => None,
            Herdr::Remote(l) => Some(
                l.pinned()
                    .context("source spoke has no verified identity")?,
            ),
        };
        Ok(crate::planning::MapSource {
            host: host.into(),
            checkout,
            path,
            spoke_id,
            herdr_session: endpoint.session(),
        })
    }
    pub(super) async fn source_call(
        &self,
        source: &crate::planning::MapSource,
        operation: crate::planning::SourceOperation,
    ) -> Result<crate::planning::SourceReply, HerdrError> {
        self.herdr_for(&source.host)
            .map_err(HerdrError::from)?
            .source_operation(
                crate::host::RequestIdentity {
                    id: "planning-source",
                    spoke: source.spoke_id.as_deref(),
                    session: &source.herdr_session,
                    target: None,
                },
                operation,
            )
            .await
    }
    pub(super) fn observation_lock<'a>(&'a self, id: &'a str) -> MapObservation<'a> {
        let gate = self
            .source_observations
            .lock()
            .unwrap()
            .entry(id.into())
            .or_default()
            .clone();
        MapObservation {
            locks: &self.source_observations,
            id,
            gate: Some(gate),
        }
    }
    pub(super) async fn register_map(
        &self,
        map_id: Option<String>,
        project: &str,
        host: &str,
        path: &str,
        ws: Option<&str>,
    ) -> Result<crate::planning::TrackedMap> {
        self.register_map_checked(map_id, project, host, path, ws, None)
            .await
    }
    pub(super) async fn register_map_checked(
        &self,
        map_id: Option<String>,
        project: &str,
        host: &str,
        path: &str,
        ws: Option<&str>,
        expected: Option<(&str, &str)>,
    ) -> Result<crate::planning::TrackedMap> {
        let id = map_id.unwrap_or_else(|| format!("map_{}", crate::random_hex(6)));
        crate::planning::valid_id(&id)?;
        let observation = self.observation_lock(&id);
        let _observation = observation.lock().await;
        self.register_map_locked(id.clone(), project, host, path, ws, expected)
            .await
    }
    async fn register_map_locked(
        &self,
        id: String,
        project: &str,
        host: &str,
        path: &str,
        ws: Option<&str>,
        expected: Option<(&str, &str)>,
    ) -> Result<crate::planning::TrackedMap> {
        crate::planning::relative(path)?;
        let checkout = {
            let store = self.store.lock().unwrap();
            store.data.ensure_active_project(project)?;
            if let Some(ws) = ws {
                crate::planning::check_workstream(&store.data, project, ws)?;
            }
            store
                .data
                .projects
                .iter()
                .find(|p| p.id == project)
                .context("unknown project")?
                .checkouts
                .get(host)
                .context("configure the project checkout on the map host first")?
                .clone()
        };
        let source = self.source_binding(host, checkout, path.into())?;
        let observed = self
            .source_call(
                &source,
                crate::planning::SourceOperation::ReadMap {
                    checkout: source.checkout.clone(),
                    path: source.path.clone(),
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!(e.message))
            .and_then(|r| r.snapshot.context("source returned no map"));
        if let Some((checkout, path)) = expected {
            anyhow::ensure!(
                source.checkout == checkout,
                "checkout changed; review registration again"
            );
            anyhow::ensure!(
                observed.as_ref().is_ok_and(|s| s.location == path),
                "artifact source changed or is unavailable; registration refused"
            );
            if let Some(map) = self
                .store
                .lock()
                .unwrap()
                .data
                .planning
                .maps
                .iter()
                .find(|m| {
                    m.project_id == project
                        && m.archive.is_none()
                        && crate::planning::same_source_host(&m.source, &source)
                        && m.source.checkout == source.checkout
                        && m.location_binding.as_deref() == Some(path)
                })
            {
                return Ok(map.clone());
            }
        }
        self.store.lock().unwrap().planning_edit(|data| {
            // An observed canonical retarget is not an owner-selected location
            // update. Only a changed selector (or an initial, unpinned source)
            // can establish a different authority here; destination edits cannot.
            let accepts_location = data
                .planning
                .maps
                .iter()
                .find(|m| m.id == id)
                .is_none_or(|m| {
                    m.location_binding.is_none()
                        || m.source.host != source.host
                        || m.source.spoke_id != source.spoke_id
                        || m.source.checkout != source.checkout
                        || m.source.path != source.path
                });
            anyhow::ensure!(
                !data.planning.detached.contains_key(&id),
                "that map ID belongs to a detached registration; register the source again for a fresh map"
            );
            if let Some(existing) = data.planning.maps.iter().find(|m| m.id != id
                && crate::planning::same_source_host(&m.source, &source)
                && ((m.source.checkout == source.checkout && m.source.path == path)
                    || (accepts_location
                        && observed
                            .as_ref()
                            .ok()
                            .is_some_and(
                                |next| m.location_binding.as_ref() == Some(&next.location)
                            ))))
            {
                anyhow::ensure!(
                    existing.archive.is_none(),
                    "authoritative map source is already registered as an archived map ({}); Restore it instead of registering it again",
                    existing.id
                );
                anyhow::bail!("authoritative map source is already registered");
            }
            if let Some(m) = data.planning.maps.iter_mut().find(|m| m.id == id) {
                anyhow::ensure!(
                    m.archive.is_none(),
                    "map is archived; Restore it before changing its registration"
                );
                anyhow::ensure!(
                    m.project_id == project,
                    "a map cannot move to another project"
                );
                // Destination defaults and aliases resolving to the same canonical
                // source do not change decision authority. Dispatch independently
                // revalidates its effective workstream and source settings.
                let same_location = match (&m.snapshot, &observed) {
                    (Some(old), Ok(next)) => {
                        old.checkout == next.checkout && old.location == next.location
                    }
                    _ => m.source.checkout == source.checkout && m.source.path == source.path,
                };
                let authority_changed = accepts_location
                    && (m.source.host != source.host
                        || m.source.spoke_id != source.spoke_id
                        || !same_location);
                if authority_changed {
                    m.registration_revision = m
                        .registration_revision
                        .checked_add(1)
                        .context("map registration revision exhausted")?;
                }
                if accepts_location {
                    if let Ok(next) = &observed {
                        m.location_binding = Some(next.location.clone());
                    } else if authority_changed {
                        m.location_binding = None;
                    }
                }
                // An unavailable read during a destination-only edit cannot
                // unpin the original source or acknowledge a future alias retarget.
                m.source = source.clone();
                m.default_workstream_id = ws.map(str::to_owned);
                m.unavailable = Some("source registration changed; refreshing".into());
            } else {
                anyhow::ensure!(
                    data.planning.maps.len() < 64,
                    "at most 64 maps may be registered"
                );
                data.planning.maps.push(crate::planning::TrackedMap {
                    id: id.clone(),
                    project_id: project.into(),
                    source: source.clone(),
                    default_workstream_id: ws.map(str::to_owned),
                    snapshot: None,
                    unavailable: Some("source has not been verified".into()),
                    last_checked_ms: 0,
                    attention_since_ms: None,
                    source_problem_since_ms: None,
                    retired_numbers: Default::default(),
                    retired_tickets: Default::default(),
                    location_binding: observed.as_ref().ok().map(|s| s.location.clone()),
                    registration_revision: 1,
                    archive: None,
                });
            }
            Ok(())
        })?;
        self.store
            .lock()
            .unwrap()
            .observe_map(&id, &source, observed)
    }
    pub(super) async fn run_source_sweep(self: Arc<Self>, sweep: SourceSweep, period: Duration) {
        let mut ticks = tokio::time::interval(period);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut active = HashSet::new();
        let mut hosts = HashMap::new();
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = ticks.tick() => {
                    for (host, ids) in self.source_sweep_work(sweep) {
                        if !active.insert(host.clone()) {
                            continue;
                        }
                        let hub = self.clone();
                        let task_host = host.clone();
                        let handle = tasks.spawn(async move {
                            for id in ids {
                                match sweep {
                                    SourceSweep::RefreshMaps => { let _ = hub.refresh_map(&id).await; }
                                    SourceSweep::ReleaseClaims => { hub.release_failed_source(&id).await; }
                                }
                            }
                            task_host
                        });
                        hosts.insert(handle.id(), host);
                    }
                }
                Some(result) = tasks.join_next_with_id() => {
                    settle_sweep_task(result, &mut hosts, &mut active);
                }
            }
        }
    }

    pub(super) fn source_sweep_work(&self, sweep: SourceSweep) -> BTreeMap<String, Vec<String>> {
        if matches!(sweep, SourceSweep::ReleaseClaims) {
            self.recover_unstarted_sources();
        }
        let store = self.store.lock().unwrap();
        let mut hosts = BTreeMap::<String, Vec<String>>::new();
        match sweep {
            SourceSweep::RefreshMaps => {
                for map in store
                    .data
                    .planning
                    .maps
                    .iter()
                    .filter(|map| map.archive.is_none())
                {
                    hosts
                        .entry(map.source.host.clone())
                        .or_default()
                        .push(map.id.clone());
                }
            }
            SourceSweep::ReleaseClaims => {
                // Only a Map claim can be released; a Document run has nothing to retry.
                for run in store
                    .data
                    .runs
                    .iter()
                    .filter(|run| run.source_release_pending())
                    // An archived run keeps its claim: Archive never leads to a map edit.
                    .filter(|run| run.archived_ms.is_none())
                    .filter(|run| !run_map_archived(&store.data, run))
                {
                    hosts
                        .entry(run.host.clone())
                        .or_default()
                        .push(run.id.clone());
                }
            }
        }
        hosts
    }
    /// Hub state only: the source is never read except by Restore's own refresh,
    /// whose failure leaves the map restored and marked unavailable.
    pub(super) async fn apply_map_lifecycle(
        &self,
        id: &str,
        action: crate::planning::MapAction,
        registration_revision: u64,
    ) -> Result<Option<crate::planning::TrackedMap>> {
        self.require_map(id)?;
        // Wait out any refresh or claim write that is mid-flight for this map.
        let observation = self.observation_lock(id);
        let _observation = observation.lock().await;
        self.store
            .lock()
            .unwrap()
            .apply_map_lifecycle(id, action, registration_revision)?;
        let find = || self.store.lock().unwrap().data.planning.map(id).cloned();
        match action {
            crate::planning::MapAction::Detach => Ok(None),
            crate::planning::MapAction::Archive => find().map(Some),
            // Re-read the source to recompute the frontier. A failed read is
            // recorded on the map; it must not undo the restore.
            crate::planning::MapAction::Restore => self
                .refresh_map_locked(id)
                .await
                .or_else(|_| find())
                .map(Some),
        }
    }
    fn require_map(&self, id: &str) -> Result<()> {
        crate::planning::valid_id(id)?;
        self.store.lock().unwrap().data.planning.map(id)?;
        Ok(())
    }
    pub(super) async fn refresh_map(&self, id: &str) -> Result<crate::planning::TrackedMap> {
        self.require_map(id)?;
        let observation = self.observation_lock(id);
        let _observation = observation.lock().await;
        self.refresh_map_locked(id).await
    }
    fn admit_local_map_read(&self, map_id: &str) -> Result<LocalMapRead> {
        const MAX_LOCAL_MAP_READS: usize = 16;
        let mut active = self.local_map_reads.lock().unwrap();
        anyhow::ensure!(
            !active.contains(map_id),
            "previous map read is still in progress"
        );
        anyhow::ensure!(
            active.len() < MAX_LOCAL_MAP_READS,
            "local map read capacity is exhausted"
        );
        active.insert(map_id.to_owned());
        Ok(LocalMapRead {
            active: self.local_map_reads.clone(),
            map_id: map_id.to_owned(),
        })
    }

    async fn refresh_map_locked(&self, id: &str) -> Result<crate::planning::TrackedMap> {
        let (map, current_checkout) = {
            let s = self.store.lock().unwrap();
            let map = s.data.planning.map(id)?.clone();
            anyhow::ensure!(
                map.archive.is_none(),
                "map is archived; Restore it to refresh"
            );
            let checkout = s
                .data
                .projects
                .iter()
                .find(|p| p.id == map.project_id)
                .and_then(|p| p.checkouts.get(&map.source.host))
                .cloned();
            (map, checkout)
        };
        let result = if map.source.host != LOCAL_HOST
            && self
                .remotes
                .lock()
                .unwrap()
                .get(&map.source.host)
                .is_none_or(|link| !link.is_connected())
        {
            Err(anyhow::anyhow!(
                "source execution host is unavailable; waiting for the host monitor"
            ))
        } else if current_checkout.as_ref() != Some(&map.source.checkout) {
            Err(anyhow::anyhow!(
                "project checkout changed; update the map registration explicitly"
            ))
        } else {
            let operation = crate::planning::SourceOperation::ReadMap {
                checkout: map.source.checkout.clone(),
                path: map.source.path.clone(),
            };
            let observed = if map.source.host == LOCAL_HOST {
                self.herdr_for(LOCAL_HOST)?;
                match self.admit_local_map_read(id) {
                    // The explicit refusal stays an error for the caller.
                    Err(e) if e.to_string().contains("still in progress") => return Err(e),
                    // Capacity exhaustion leaves the map unreadable, so record it.
                    Err(e) => Err(e),
                    Ok(admission) => {
                        let worker = tokio::task::spawn_blocking(move || {
                            // The read can outlive its caller's deadline on a stalled mount.
                            let _admission = admission;
                            crate::planning::execute_sync(operation)
                        });
                        match tokio::time::timeout(crate::host::SOURCE_TIMEOUT, worker).await {
                            Ok(Ok(reply)) => reply,
                            Ok(Err(e)) => Err(anyhow::anyhow!("map read worker failed: {e}")),
                            Err(_) => Err(anyhow::anyhow!(
                                "source operation timed out; its outcome is uncertain"
                            )),
                        }
                    }
                }
            } else {
                self.source_call(&map.source, operation)
                    .await
                    .map_err(|e| anyhow::anyhow!(e.message))
            };
            observed.and_then(|reply| reply.snapshot.context("source returned no map"))
        };
        self.store
            .lock()
            .unwrap()
            .observe_map(id, &map.source, result)
    }
    pub(super) async fn prepare_map_decision(
        &self,
        id: &str,
        ticket: u32,
        authority: crate::planning::DecisionAuthority,
        revision: String,
        request_id: &str,
        answer: &str,
    ) -> Result<crate::planning::DecisionStatus> {
        self.require_map(id)?;
        crate::planning::valid_id(request_id)?;
        anyhow::ensure!(
            !answer.trim().is_empty() && answer.chars().count() <= crate::state::MAX_TEXT,
            "decision answer must contain 1 to {} characters",
            crate::state::MAX_TEXT
        );
        let lock = self.observation_lock(id);
        let _guard = lock.lock().await;
        let map = self.refresh_map_locked(id).await?;
        authority.validate(&map)?;
        let record = crate::planning::DecisionRecord::new(id, ticket, authority, revision, answer);
        self.store
            .lock()
            .unwrap()
            .prepare_decision(request_id, record)?;
        self.map_decision_status_locked(id, ticket, request_id)
            .await
    }
    pub(super) async fn map_decision_status(
        &self,
        id: &str,
        ticket: u32,
        request_id: &str,
    ) -> Result<crate::planning::DecisionStatus> {
        self.require_map(id)?;
        crate::planning::valid_id(request_id)?;
        let lock = self.observation_lock(id);
        let _guard = lock.lock().await;
        self.refresh_map_locked(id).await?;
        self.map_decision_status_locked(id, ticket, request_id)
            .await
    }
    async fn map_decision_status_locked(
        &self,
        id: &str,
        ticket: u32,
        request_id: &str,
    ) -> Result<crate::planning::DecisionStatus> {
        use crate::planning::{
            DecisionMarkers as Markers, DecisionPhase as Phase, DecisionReadOutcome as Outcome,
            DecisionStatus,
        };
        let (map, record, active) = {
            let store = self.store.lock().unwrap();
            let map = store.data.planning.map(id)?.clone();
            let active = store.data.ensure_active_project(&map.project_id).is_ok();
            (
                map,
                store.data.planning.decisions.get(request_id).cloned(),
                active,
            )
        };
        let Some(mut record) = record else {
            return Ok(DecisionStatus{request_id:request_id.into(),record:None,outcome:Outcome::Uncertain{error:"No authoritative receipt exists for this saved request. Inspect the original tracker; the request will not be repeated".into()},retry_allowed:false});
        };
        anyhow::ensure!(
            record.map_id == id && record.ticket == ticket,
            "decision request belongs to another map or ticket"
        );
        let mut retry_allowed = false;
        let outcome = match record.phase {
            Phase::Committed => Outcome::Confirmed,
            Phase::Refused => Outcome::Refused,
            _ => {
                if record.authority.validate(&map).is_err() {
                    Outcome::Uncertain{error:"The original decision authority changed. Inspect its original source; nothing will be resent".into()}
                } else {
                    let mut source = map.source.clone();
                    source.checkout = record.authority.checkout.clone();
                    source.path = Path::new(&record.authority.location)
                        .strip_prefix(&record.authority.checkout)?
                        .to_str()
                        .context("source path is not UTF-8")?
                        .into();
                    let reply = self
                        .source_call(
                            &source,
                            crate::planning::SourceOperation::InspectDecision {
                                checkout: source.checkout.clone(),
                                path: source.path.clone(),
                                location: record.authority.location.clone(),
                                ticket,
                                request_id: request_id.into(),
                                answer_hash: record.answer_hash.clone(),
                                legacy_hash: record.legacy_hash.clone(),
                            },
                        )
                        .await;
                    match reply {
                        Err(error) => Outcome::Uncertain {
                            error: error.message,
                        },
                        Ok(reply) => match reply
                            .decision
                            .context("source returned no decision inspection")?
                        {
                            Markers::Committed => {
                                self.store
                                    .lock()
                                    .unwrap()
                                    .observe_decision(request_id, Phase::Committed)?;
                                record.phase = Phase::Committed;
                                Outcome::Confirmed
                            }
                            Markers::Refused => {
                                self.store
                                    .lock()
                                    .unwrap()
                                    .observe_decision(request_id, Phase::Refused)?;
                                record.phase = Phase::Refused;
                                Outcome::Refused
                            }
                            Markers::Absent if record.phase == Phase::Prepared => {
                                let snapshot = reply.snapshot.context("source returned no map")?;
                                let held = crate::planning::held_run_tokens(
                                    &self.store.lock().unwrap().data.runs,
                                    id,
                                );
                                retry_allowed = active
                                    && map.unavailable.is_none()
                                    && !map.retired_numbers.contains(&ticket)
                                    && snapshot.revision == record.revision
                                    && snapshot.tickets.iter().any(|row| {
                                        row.number == ticket
                                            && (row.frontier()
                                                || (row.owner_decision
                                                    && row.status == "claimed"
                                                    && row.reason.as_deref() == Some("claimed")
                                                    && row
                                                        .claim
                                                        .as_ref()
                                                        .is_some_and(|c| held.contains(c))))
                                    });
                                Outcome::NotSent
                            }
                            marker => {
                                if marker == Markers::Partial && record.phase == Phase::Prepared {
                                    self.store
                                        .lock()
                                        .unwrap()
                                        .observe_decision(request_id, Phase::Uncertain)?;
                                    record.phase = Phase::Uncertain;
                                }
                                Outcome::Uncertain{error:"The decision is partial or its admitted write is unconfirmed. Inspect the ticket and map; checking never completes or repeats source writes".into()}
                            }
                        },
                    }
                }
            }
        };
        Ok(DecisionStatus {
            request_id: request_id.into(),
            record: Some(record),
            outcome,
            retry_allowed,
        })
    }
    pub(super) async fn resolve_map_decision(
        &self,
        id: &str,
        ticket: u32,
        authority: crate::planning::DecisionAuthority,
        revision: String,
        request_id: String,
        answer: String,
    ) -> Result<crate::planning::TrackedMap> {
        use crate::planning::{DecisionPhase as Phase, DecisionReadOutcome as Outcome};
        self.require_map(id)?;
        let observation = self.observation_lock(id);
        let _observation = observation.lock().await;
        let map = self.refresh_map_locked(id).await?;
        authority.validate(&map)?;
        anyhow::ensure!(map.unavailable.is_none(), "map source is unavailable");
        let record = crate::planning::DecisionRecord::new(
            id,
            ticket,
            authority.clone(),
            revision.clone(),
            &answer,
        );
        let admitted = self
            .store
            .lock()
            .unwrap()
            .admit_decision(&request_id, record)?;
        if !admitted {
            let status = self
                .map_decision_status_locked(id, ticket, &request_id)
                .await?;
            return match status.outcome {
                Outcome::Confirmed=>Ok(map),
                Outcome::Refused=>Err(crate::planning::DecisionRefused("decision was refused without source writes; review a fresh answer".into()).into()),
                _=>Err(anyhow::anyhow!("Decision outcome is uncertain. Inspect its source; the admitted write will not be repeated")),
            };
        }
        let mut canonical_source = map.source.clone();
        canonical_source.checkout = authority.checkout.clone();
        canonical_source.path = Path::new(&authority.location)
            .strip_prefix(&authority.checkout)?
            .to_str()
            .context("source path is not UTF-8")?
            .into();
        // Only a claim tied to a linked run of this map may be resolved over.
        let held_claim = {
            let store = self.store.lock().unwrap();
            let held = crate::planning::held_run_tokens(&store.data.runs, id);
            store
                .data
                .planning
                .maps
                .iter()
                .find(|m| m.id == id)
                .and_then(|m| m.snapshot.as_ref())
                .and_then(|s| s.tickets.iter().find(|t| t.number == ticket))
                .and_then(|t| t.claim.clone())
                .filter(|c| held.contains(c))
        };
        let result = self
            .source_call(
                &canonical_source,
                crate::planning::SourceOperation::Resolve {
                    location: authority.location,
                    checkout: canonical_source.checkout.clone(),
                    path: canonical_source.path.clone(),
                    ticket,
                    revision,
                    request_id: request_id.clone(),
                    answer,
                    held_claim,
                },
            )
            .await;
        let phase = match &result {
            Ok(_) => Phase::Committed,
            Err(error) if error.kind == "decision_refused" => Phase::Refused,
            _ => Phase::Uncertain,
        };
        self.store
            .lock()
            .unwrap()
            .observe_decision(&request_id, phase)?;
        let result = result.map_err(|error| {
            if error.kind == "decision_refused" {
                anyhow::Error::new(crate::planning::DecisionRefused(error.message))
            } else {
                anyhow::anyhow!(error.message)
            }
        })?;
        self.store.lock().unwrap().observe_map(
            id,
            &map.source,
            result.snapshot.context("source returned no map"),
        )
    }
}

/// Account for one finished sweep task. A panicking host task is logged and
/// its host freed for the next tick; it must not end the sweeper and abort
/// every other host's tasks.
pub(super) fn settle_sweep_task(
    result: Result<(tokio::task::Id, String), tokio::task::JoinError>,
    hosts: &mut HashMap<tokio::task::Id, String>,
    active: &mut HashSet<String>,
) {
    match result {
        Ok((id, host)) => {
            hosts.remove(&id);
            active.remove(&host);
        }
        Err(error) => {
            let host = hosts.remove(&error.id());
            eprintln!(
                "source sweep task for {} failed: {error}",
                host.as_deref().unwrap_or("an unknown host")
            );
            if let Some(host) = host {
                active.remove(&host);
            }
        }
    }
}
