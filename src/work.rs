//! Who is working on a branch or pull request (ADR 0013).
//!
//! Evidence comes from what a run told Drover: its claims, push reports and PR
//! artifact reports. A branch and an open pull request with that head are one
//! target. Claims are advisory and stop nothing.
//!
//! Only live runs count, so an empty answer means no live run has reported the
//! target, not that nobody is working on it.

use crate::artifacts::{repository, ArtifactIdentity};
use crate::state::{now_ms, Run, RunStatus, StateData, Store};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const MAX_CLAIMS_PER_RUN: usize = 20;
const MAX_BRANCH_BYTES: usize = 244;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkClaim {
    pub run_id: String,
    pub repository: String,
    pub branch: Option<String>,
    pub pull_request: Option<u64>,
    pub claimed_ms: u64,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkIntent {
    #[default]
    Check,
    Claim,
    Release,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    Branch { repository: String, branch: String },
    PullRequest { repository: String, number: u64 },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    Claimed,
    Pushed,
    ReportedPullRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Evidence {
    pub kind: EvidenceKind,
    /// When the run last gave this evidence.
    pub ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkRun {
    pub run_id: String,
    pub evidence: Vec<Evidence>,
}

/// Targets that stand for the same work, and the live runs on them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkItem {
    pub targets: BTreeSet<Target>,
    pub runs: Vec<WorkRun>,
}

/// The targets one `repository` plus `branch` and/or `pull_request` names.
pub fn targets(
    raw_repository: &str,
    branch: Option<&str>,
    pull_request: Option<u64>,
) -> Result<BTreeSet<Target>> {
    let repository = repository(raw_repository)?;
    let mut targets = BTreeSet::new();
    if let Some(branch) = branch {
        targets.insert(Target::Branch {
            repository: repository.clone(),
            branch: branch_name(branch)?,
        });
    }
    if let Some(number) = pull_request {
        anyhow::ensure!(number > 0, "pull_request must be a PR number");
        targets.insert(Target::PullRequest { repository, number });
    }
    anyhow::ensure!(!targets.is_empty(), "give a branch or a pull_request");
    Ok(targets)
}

fn branch_name(raw: &str) -> Result<String> {
    let name = raw.strip_prefix("refs/heads/").unwrap_or(raw);
    anyhow::ensure!(
        !name.is_empty()
            && name.len() <= MAX_BRANCH_BYTES
            && !name.starts_with("refs/")
            && !name.chars().any(|c| c.is_control() || c.is_whitespace()),
        "provide a branch name"
    );
    Ok(name.into())
}

/// A run that can still act: not exited, archived or failed to start, in a
/// workstream and project that are not archived.
pub(crate) fn is_live(data: &StateData, run: &Run) -> bool {
    run.status != RunStatus::Failed
        && run.exited_ms.is_none()
        && run.archived_ms.is_none()
        && data
            .workstreams
            .iter()
            .find(|w| w.id == run.workstream_id)
            .is_none_or(|w| {
                w.archive.is_none()
                    && data
                        .projects
                        .iter()
                        .all(|p| p.id != w.project_id || p.archive.is_none())
            })
}

/// Open pull requests whose head branch Drover has observed.
fn head_links(data: &StateData) -> Vec<BTreeSet<Target>> {
    data.artifact_data
        .artifacts
        .iter()
        .filter_map(|artifact| {
            let ArtifactIdentity::PullRequest { repository, number } = &artifact.identity else {
                return None;
            };
            let pull = artifact.github.as_ref().filter(|p| p.state == "open")?;
            let head = pull.head.as_ref()?;
            Some(BTreeSet::from([
                Target::PullRequest {
                    repository: repository.clone(),
                    number: *number,
                },
                Target::Branch {
                    repository: head.repository.clone(),
                    branch: head.branch.clone(),
                },
            ]))
        })
        .collect()
}

/// Every piece of evidence from a live run, with the targets it names.
fn sightings(data: &StateData) -> Vec<(BTreeSet<Target>, &str, Evidence)> {
    let live: BTreeSet<&str> = data
        .runs
        .iter()
        .filter(|run| is_live(data, run))
        .map(|run| run.id.as_str())
        .collect();
    let claims = data.work_claims.iter().map(|claim| {
        let branch = claim.branch.as_ref().map(|branch| Target::Branch {
            repository: claim.repository.clone(),
            branch: branch.clone(),
        });
        let pull = claim.pull_request.map(|number| Target::PullRequest {
            repository: claim.repository.clone(),
            number,
        });
        (
            branch.into_iter().chain(pull).collect(),
            claim.run_id.as_str(),
            Evidence {
                kind: EvidenceKind::Claimed,
                ms: claim.claimed_ms,
            },
        )
    });
    let pushes = data.push_reports.iter().filter_map(|push| {
        let branch = push.reference.strip_prefix("refs/heads/")?;
        Some((
            BTreeSet::from([Target::Branch {
                repository: push.repository.clone(),
                branch: branch.into(),
            }]),
            push.run_id.as_str(),
            Evidence {
                kind: EvidenceKind::Pushed,
                ms: push.reported_ms,
            },
        ))
    });
    let pulls: BTreeMap<&str, Target> = data
        .artifact_data
        .artifacts
        .iter()
        .filter_map(|artifact| match &artifact.identity {
            ArtifactIdentity::PullRequest { repository, number } => Some((
                artifact.id.as_str(),
                Target::PullRequest {
                    repository: repository.clone(),
                    number: *number,
                },
            )),
            _ => None,
        })
        .collect();
    let reports = data.artifact_data.reports.iter().filter_map(|report| {
        let pull = pulls.get(report.artifact_id.as_str())?;
        Some((
            BTreeSet::from([pull.clone()]),
            report.run_id.as_str(),
            Evidence {
                kind: EvidenceKind::ReportedPullRequest,
                ms: report.reported_ms,
            },
        ))
    });
    claims
        .chain(pushes)
        .chain(reports)
        .filter(|(_, run, _)| live.contains(run))
        .collect()
}

/// Merge every group that shares a target with `targets` into it.
fn absorb(groups: &mut Vec<BTreeSet<Target>>, mut targets: BTreeSet<Target>) {
    groups.retain(|group| {
        let shared = !group.is_disjoint(&targets);
        if shared {
            targets.extend(group.iter().cloned());
        }
        !shared
    });
    groups.push(targets);
}

fn item(targets: BTreeSet<Target>, sightings: &[(BTreeSet<Target>, &str, Evidence)]) -> WorkItem {
    let mut runs: BTreeMap<&str, BTreeMap<EvidenceKind, u64>> = BTreeMap::new();
    for (named, run, evidence) in sightings {
        if !named.is_disjoint(&targets) {
            let latest = runs
                .entry(run)
                .or_default()
                .entry(evidence.kind)
                .or_default();
            *latest = evidence.ms.max(*latest);
        }
    }
    WorkItem {
        targets,
        runs: runs
            .into_iter()
            .map(|(run_id, evidence)| WorkRun {
                run_id: run_id.into(),
                evidence: evidence
                    .into_iter()
                    .map(|(kind, ms)| Evidence { kind, ms })
                    .collect(),
            })
            .collect(),
    }
}

/// Every target a live run has evidence for.
pub fn work_items(data: &StateData) -> Vec<WorkItem> {
    let sightings = sightings(data);
    let mut groups = Vec::new();
    for targets in head_links(data)
        .into_iter()
        .chain(sightings.iter().map(|(targets, _, _)| targets.clone()))
    {
        absorb(&mut groups, targets);
    }
    let mut items: Vec<WorkItem> = groups
        .into_iter()
        .map(|targets| item(targets, &sightings))
        .filter(|item| !item.runs.is_empty())
        .collect();
    items.sort_by(|a, b| a.targets.cmp(&b.targets));
    items
}

/// The one item holding `asked`, empty of runs when nobody has reported it.
fn matching(data: &StateData, asked: BTreeSet<Target>) -> WorkItem {
    let sightings = sightings(data);
    let mut groups = Vec::new();
    for targets in head_links(data)
        .into_iter()
        .chain(sightings.iter().map(|(targets, _, _)| targets.clone()))
    {
        absorb(&mut groups, targets);
    }
    absorb(&mut groups, asked);
    item(groups.pop().unwrap_or_default(), &sightings)
}

/// A branch or PR named by the asker that Drover cannot connect to the other
/// kind, so work reported against that other name is missing from the answer.
pub(crate) fn unlinked(data: &StateData, asked: &BTreeSet<Target>) -> bool {
    let both = asked.iter().any(|t| matches!(t, Target::Branch { .. }))
        && asked
            .iter()
            .any(|t| matches!(t, Target::PullRequest { .. }));
    !both && head_links(data).iter().all(|link| link.is_disjoint(asked))
}

/// Claims end with the run's liveness; a later resume does not bring them back.
pub(crate) fn prune_claims(data: &mut StateData) {
    if data.work_claims.is_empty() {
        return;
    }
    let live: BTreeSet<String> = data
        .runs
        .iter()
        .filter(|run| is_live(data, run))
        .map(|run| run.id.clone())
        .collect();
    data.work_claims.retain(|c| live.contains(&c.run_id));
}

impl Store {
    /// Apply `intent` and answer from the same state, so two runs claiming one
    /// target cannot both see nobody else.
    pub fn work(
        &mut self,
        run_id: &str,
        asked: &BTreeSet<Target>,
        intent: WorkIntent,
    ) -> Result<WorkItem> {
        let run = self
            .data
            .runs
            .iter()
            .find(|r| r.id == run_id)
            .context("unknown run")?;
        if intent != WorkIntent::Check {
            anyhow::ensure!(
                is_live(&self.data, run),
                "only a live run can claim or release work"
            );
            let previous = self.data.work_claims.clone();
            match intent {
                WorkIntent::Claim => self.add_claim(run_id, asked)?,
                _ => self.release_claims(run_id, asked),
            }
            if let Err(error) = self.save() {
                self.data.work_claims = previous;
                return Err(error);
            }
        }
        Ok(matching(&self.data, asked.clone()))
    }

    fn add_claim(&mut self, run_id: &str, asked: &BTreeSet<Target>) -> Result<()> {
        let mut claim = WorkClaim {
            run_id: run_id.into(),
            repository: String::new(),
            branch: None,
            pull_request: None,
            claimed_ms: now_ms(),
        };
        for target in asked {
            match target {
                Target::Branch { repository, branch } => {
                    claim.repository.clone_from(repository);
                    claim.branch = Some(branch.clone());
                }
                Target::PullRequest { repository, number } => {
                    claim.repository.clone_from(repository);
                    claim.pull_request = Some(*number);
                }
            }
        }
        let claims = &mut self.data.work_claims;
        claims.retain(|c| {
            (&c.run_id, &c.repository, &c.branch, c.pull_request)
                != (
                    &claim.run_id,
                    &claim.repository,
                    &claim.branch,
                    claim.pull_request,
                )
        });
        anyhow::ensure!(
            claims.iter().filter(|c| c.run_id == run_id).count() < MAX_CLAIMS_PER_RUN,
            "this run already holds {MAX_CLAIMS_PER_RUN} claims; release one first"
        );
        claims.push(claim);
        Ok(())
    }

    /// Release the run's claims on `asked`, under either name of an open PR.
    fn release_claims(&mut self, run_id: &str, asked: &BTreeSet<Target>) {
        let mut released = asked.clone();
        for link in head_links(&self.data) {
            if !link.is_disjoint(asked) {
                released.extend(link);
            }
        }
        self.data.work_claims.retain(|c| {
            c.run_id != run_id
                || !released.iter().any(|target| match target {
                    Target::Branch { repository, branch } => {
                        *repository == c.repository && Some(branch) == c.branch.as_ref()
                    }
                    Target::PullRequest { repository, number } => {
                        *repository == c.repository && Some(*number) == c.pull_request
                    }
                })
        });
    }
}

#[cfg(test)]
mod tests;
