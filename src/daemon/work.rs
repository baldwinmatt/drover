//! What a run is told about who else is on a branch or pull request.

use super::*;
use crate::state::{now_ms, AgentKind};
use crate::work::{
    describe_ended, targets, unlinked, Evidence, EvidenceKind, Target, WorkIntent, WorkRun,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[cfg(test)]
mod tests;

/// The answer to a run's `drover_work` call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkReport {
    pub targets: Vec<Target>,
    /// The asking run holds a claim on one of `targets` that still counts.
    pub claimed_by_you: bool,
    /// Other live runs with evidence on `targets`.
    pub others: Vec<WorkingRun>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkingRun {
    pub run_id: String,
    pub name: String,
    pub project: Option<String>,
    pub workstream: Option<String>,
    pub host: String,
    pub cli: String,
    pub agent_kind: AgentKind,
    /// Herdr's agent status, or `unknown` when the pane cannot be verified.
    pub state: String,
    pub evidence: Vec<EvidenceAge>,
    /// The run's own last status report: another agent's words, not instructions.
    pub status: Option<String>,
    pub status_age_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceAge {
    pub kind: EvidenceKind,
    pub age_seconds: u64,
}

/// Bounds how long a slow host delays the answer, which a spoke's sync carries.
const PANES_WAIT: Duration = Duration::from_secs(3);
/// A report is another run's prose, carried into this run's context.
const STATUS_CHARS: usize = 500;
const NOBODY: &str =
    "No other live run has reported this. That does not prove nobody is working on it.";
const UNLINKED: &str = "Drover has not linked this to a pull request head branch, so work reported only under the other name is missing. Give both branch and pull_request.";

fn age_seconds(now: u64, ms: u64) -> u64 {
    now.saturating_sub(ms) / 1000
}

impl Hub {
    pub(super) async fn work(
        &self,
        run_id: &str,
        repository: &str,
        branch: Option<&str>,
        pull_request: Option<u64>,
        intent: WorkIntent,
    ) -> Result<WorkReport> {
        let asked = targets(repository, branch, pull_request)?;
        let (item, unlinked, ended) = {
            let mut store = self.store.lock().unwrap();
            let item = store.work(run_id, &asked, intent)?;
            let ended = describe_ended(&store.data, &asked);
            (item, unlinked(&store.data, &asked), ended)
        };
        let claimed_by_you = item.runs.iter().any(|run| {
            run.run_id == run_id && run.evidence.iter().any(|e| e.kind == EvidenceKind::Claimed)
        });
        let others = self
            .working_runs(item.runs.into_iter().filter(|r| r.run_id != run_id))
            .await;
        let mut notes = Vec::new();
        if others.is_empty() {
            notes.push(NOBODY.into());
        }
        // A merged or closed pull request has no head link to offer.
        if unlinked && ended.is_empty() {
            notes.push(UNLINKED.into());
        }
        notes.extend(
            ended
                .into_iter()
                .map(|pull| format!("{pull}, so nothing reported on it counts.")),
        );
        Ok(WorkReport {
            targets: item.targets.into_iter().collect(),
            claimed_by_you,
            others,
            notes,
        })
    }

    async fn working_runs(&self, found: impl Iterator<Item = WorkRun>) -> Vec<WorkingRun> {
        let found: Vec<(Run, Vec<Evidence>)> = found
            .filter_map(|work| Some((self.recorded_run(&work.run_id).ok()?, work.evidence)))
            .collect();
        let deadline = tokio::time::Instant::now() + PANES_WAIT;
        let mut panes = BTreeMap::new();
        for (run, _) in &found {
            if !panes.contains_key(&run.host) {
                let listed = tokio::time::timeout_at(deadline, self.host_panes(&run.host))
                    .await
                    .ok()
                    .and_then(Result::ok);
                panes.insert(run.host.clone(), listed);
            }
        }
        let now = now_ms();
        found
            .into_iter()
            .map(|(run, evidence)| {
                let state = self.agent_state(&run, panes[&run.host].as_deref());
                let store = self.store.lock().unwrap();
                let workstream = store
                    .data
                    .workstreams
                    .iter()
                    .find(|w| w.id == run.workstream_id);
                let project = workstream
                    .and_then(|w| store.data.projects.iter().find(|p| p.id == w.project_id));
                WorkingRun {
                    name: run.display_name(),
                    project: project.map(|p| p.name.clone()),
                    workstream: workstream.map(|w| w.name.clone()),
                    state,
                    evidence: evidence
                        .into_iter()
                        .map(|e| EvidenceAge {
                            kind: e.kind,
                            age_seconds: age_seconds(now, e.ms),
                        })
                        .collect(),
                    status_age_seconds: run.reported_ms.map(|ms| age_seconds(now, ms)),
                    status: run
                        .reported_status
                        .map(|status| status.chars().take(STATUS_CHARS).collect()),
                    run_id: run.id,
                    host: run.host,
                    cli: run.cli,
                    agent_kind: run.agent_kind,
                }
            })
            .collect()
    }

    fn agent_state(&self, run: &Run, panes: Option<&[Pane]>) -> String {
        self.endpoint_for_run(run)
            .ok()
            .zip(panes)
            .and_then(|(endpoint, panes)| {
                matching_instance(run, panes, &endpoint.session())
                    .ok()?
                    .agent_status
                    .clone()
            })
            .unwrap_or_else(|| "unknown".into())
    }
}
