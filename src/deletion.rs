//! Preview-bound deletion of Drover records. External files and panes are never
//! touched; native absence is verified by the daemon before this transaction.
use crate::artifacts::AttachmentScope;
use crate::state::{Run, StateData, Store};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Target {
    Project(String),
    Workstream(String),
    Run(String),
}

/// A concrete record that the owner can open to resolve a deletion refusal.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Blocker {
    pub target: Target,
    pub name: String,
    pub reason: String,
}
impl Blocker {
    pub fn run(run: &Run, error: anyhow::Error) -> Self {
        Self {
            target: Target::Run(run.id.clone()),
            name: run.display_name(),
            reason: error.to_string().replace("archive host", "execution host"),
        }
    }
}
#[derive(Debug)]
pub struct Blocked(pub Vec<Blocker>);
impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Deletion blocked; open the listed records to resolve {} blocker(s)",
            self.0.len()
        )
    }
}
impl std::error::Error for Blocked {}
pub(crate) fn reject_blockers(mut blockers: Vec<Blocker>) -> Result<()> {
    blockers.sort_by(|a, b| (&a.target, &a.reason).cmp(&(&b.target, &b.reason)));
    blockers.dedup();
    if blockers.is_empty() {
        Ok(())
    } else {
        Err(Blocked(blockers).into())
    }
}

/// Only identity needed to refuse delayed reports and retire a remote capability.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RetiredRun {
    pub host: String,
    pub spoke_id: Option<String>,
    pub target: Option<crate::herdr::HerdrTarget>,
    pub remote_pending: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Counts {
    pub projects: usize,
    pub workstreams: usize,
    pub runs: usize,
    pub maps: usize,
    pub tickets: usize,
    pub questions: usize,
    #[serde(default)]
    pub question_batches: usize,
    #[serde(default)]
    pub question_batch_submissions: usize,
    #[serde(default)]
    pub question_answer_receipts: usize,
    pub workflows: usize,
    pub attachments: usize,
    pub artifact_reports: usize,
    pub artifacts_forgotten: usize,
    pub shared_artifacts_retained: usize,
    pub attention_items: usize,
    pub push_reports: usize,
    pub repository_watches: usize,
}
/// A run archived without verifying its process: deleting its records does not
/// stop or close anything, so the owner handles the process separately.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnverifiedRun {
    pub run_id: String,
    pub run_name: String,
    pub recorded_session: String,
    pub current_target: String,
    pub probe: String,
}

/// A ticket claim held by a selected run. Deletion never edits map Markdown.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeldClaim {
    pub run_id: String,
    pub map_id: String,
    pub ticket: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Preview {
    #[serde(default)]
    pub unverified_runs: Vec<UnverifiedRun>,
    #[serde(default)]
    pub held_claims: Vec<HeldClaim>,
    pub target: Target,
    pub confirmation: String,
    pub counts: Counts,
    pub checkout_paths_retained: BTreeMap<String, Vec<String>>,
    pub revision: String,
}

struct Selection {
    projects: BTreeSet<String>,
    workstreams: BTreeSet<String>,
    runs: BTreeSet<String>,
}
impl Selection {
    fn attachment(&self, scope: &AttachmentScope) -> bool {
        match scope {
            AttachmentScope::Project(id) => self.projects.contains(id),
            AttachmentScope::Workstream(id) => self.workstreams.contains(id),
        }
    }
}
impl StateData {
    fn deletion_selection(&self, target: &Target) -> Result<Selection> {
        let mut s = Selection {
            projects: BTreeSet::new(),
            workstreams: BTreeSet::new(),
            runs: BTreeSet::new(),
        };
        match target {
            Target::Project(id) => {
                ensure!(
                    self.projects.iter().any(|p| p.id == *id),
                    "Unknown project; deletion may already have completed"
                );
                s.projects.insert(id.clone());
                s.workstreams.extend(
                    self.workstreams
                        .iter()
                        .filter(|w| w.project_id == *id)
                        .map(|w| w.id.clone()),
                );
            }
            Target::Workstream(id) => {
                ensure!(
                    self.workstreams.iter().any(|w| w.id == *id),
                    "Unknown workstream; deletion may already have completed"
                );
                s.workstreams.insert(id.clone());
            }
            Target::Run(id) => {
                ensure!(
                    self.runs.iter().any(|r| r.id == *id),
                    "Unknown run; deletion may already have completed"
                );
                s.runs.insert(id.clone());
            }
        }
        s.runs.extend(
            self.runs
                .iter()
                .filter(|r| s.workstreams.contains(&r.workstream_id))
                .map(|r| r.id.clone()),
        );
        Ok(s)
    }
    pub fn deletion_runs(&self, target: &Target) -> Result<Vec<Run>> {
        let s = self.deletion_selection(target)?;
        Ok(self
            .runs
            .iter()
            .filter(|r| s.runs.contains(&r.id))
            .cloned()
            .collect())
    }
    pub(crate) fn deletion_blocker(&self, target: &Target, reason: impl Into<String>) -> Blocker {
        let name = match target {
            Target::Project(id) => self
                .projects
                .iter()
                .find(|p| p.id == *id)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| id.clone()),
            Target::Workstream(id) => self
                .workstreams
                .iter()
                .find(|w| w.id == *id)
                .map(|w| w.name.clone())
                .unwrap_or_else(|| id.clone()),
            Target::Run(id) => self
                .runs
                .iter()
                .find(|r| r.id == *id)
                .map(Run::display_name)
                .unwrap_or_else(|| id.clone()),
        };
        Blocker {
            target: target.clone(),
            name,
            reason: reason.into(),
        }
    }
    pub(crate) fn deletion_blockers(&self, target: &Target) -> Result<Vec<Blocker>> {
        Ok(self.deletion_blockers_for(&self.deletion_selection(target)?))
    }
    fn deletion_blockers_for(&self, s: &Selection) -> Vec<Blocker> {
        let mut blockers = Vec::new();
        for p in self
            .projects
            .iter()
            .filter(|p| s.projects.contains(&p.id) && p.archive.is_none())
        {
            blockers.push(self.deletion_blocker(
                &Target::Project(p.id.clone()),
                "Archive the project before deleting it",
            ));
        }
        for w in self
            .workstreams
            .iter()
            .filter(|w| s.workstreams.contains(&w.id) && w.archive.is_none())
        {
            blockers.push(self.deletion_blocker(
                &Target::Workstream(w.id.clone()),
                "Archive this workstream before deleting it",
            ));
        }
        for project in self
            .projects
            .iter()
            .filter(|project| s.projects.contains(&project.id))
        {
            if self.planning.decisions.values().any(|record| {
                record.unsettled()
                    && self
                        .planning
                        .maps
                        .iter()
                        .any(|map| map.id == record.map_id && map.project_id == project.id)
            }) {
                blockers.push(self.deletion_blocker(
                    &Target::Project(project.id.clone()),
                    "Reconcile the pending owner decision before deleting its project",
                ));
            }
        }
        let runs: Vec<_> = self
            .runs
            .iter()
            .filter(|r| s.runs.contains(&r.id))
            .cloned()
            .collect();
        for r in runs.iter().filter(|r| r.archived_ms.is_none()) {
            blockers.push(self.deletion_blocker(
                &Target::Run(r.id.clone()),
                "Archive this run before deleting it",
            ));
        }
        for b in self.archive_pending_blockers(&runs) {
            blockers.push(self.deletion_blocker(&Target::Run(b.run_id), b.reason));
        }
        blockers
    }
    /// No native observation can substitute for the durable archived state.
    pub fn deletion_preview(&self, target: &Target) -> Result<Preview> {
        let s = self.deletion_selection(target)?;
        let projects: Vec<_> = self
            .projects
            .iter()
            .filter(|p| s.projects.contains(&p.id))
            .collect();
        let workstreams: Vec<_> = self
            .workstreams
            .iter()
            .filter(|w| s.workstreams.contains(&w.id))
            .collect();
        let runs: Vec<_> = self
            .runs
            .iter()
            .filter(|r| s.runs.contains(&r.id))
            .collect();
        reject_blockers(self.deletion_blockers_for(&s))?;
        let mut remaining = self.clone();
        remaining.remove_selected(&s);
        let impacted = self.deletion_artifacts(&s);
        let forgotten =
            self.artifact_data.artifacts.len() - remaining.artifact_data.artifacts.len();
        let counts = Counts {
            projects: projects.len(),
            workstreams: workstreams.len(),
            runs: runs.len(),
            maps: self.planning.maps.len() - remaining.planning.maps.len(),
            tickets: self
                .planning
                .maps
                .iter()
                .filter(|m| s.projects.contains(&m.project_id))
                .filter_map(|m| m.snapshot.as_ref())
                .map(|m| m.tickets.len())
                .sum(),
            questions: self.questions.len() - remaining.questions.len(),
            question_batches: self.question_batches.len() - remaining.question_batches.len(),
            question_batch_submissions: self
                .question_batches
                .iter()
                .filter(|b| s.runs.contains(&b.run_id))
                .map(|b| b.submissions.len())
                .sum(),
            question_answer_receipts: self.remote_answer_receipts.len()
                - remaining.remote_answer_receipts.len(),
            workflows: self.workflows.len() - remaining.workflows.len(),
            attachments: self.artifact_data.attachments.len()
                - remaining.artifact_data.attachments.len(),
            artifact_reports: self.artifact_data.reports.len()
                - remaining.artifact_data.reports.len(),
            artifacts_forgotten: forgotten,
            shared_artifacts_retained: impacted
                .iter()
                .filter(|id| {
                    remaining
                        .artifact_data
                        .artifacts
                        .iter()
                        .any(|a| &a.id == *id)
                })
                .count(),
            attention_items: self.artifact_data.attention.len()
                - remaining.artifact_data.attention.len(),
            push_reports: self.push_reports.len() - remaining.push_reports.len(),
            repository_watches: self.artifact_data.watches.len()
                - remaining.artifact_data.watches.len(),
        };
        let confirmation = match target {
            Target::Project(id) => self
                .projects
                .iter()
                .find(|p| &p.id == id)
                .unwrap()
                .slug
                .clone(),
            Target::Workstream(id) => self
                .workstreams
                .iter()
                .find(|w| &w.id == id)
                .unwrap()
                .slug
                .clone(),
            Target::Run(id) => self
                .runs
                .iter()
                .find(|r| &r.id == id)
                .unwrap()
                .display_name(),
        };
        let mut paths: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let parents: BTreeSet<_> = workstreams
            .iter()
            .map(|w| &w.project_id)
            .chain(projects.iter().map(|p| &p.id))
            .chain(runs.iter().filter_map(|r| {
                self.workstreams
                    .iter()
                    .find(|w| w.id == r.workstream_id)
                    .map(|w| &w.project_id)
            }))
            .collect();
        for p in self.projects.iter().filter(|p| parents.contains(&p.id)) {
            for (host, path) in &p.checkouts {
                paths.entry(host.clone()).or_default().insert(path.clone());
            }
        }
        for r in &runs {
            paths
                .entry(r.host.clone())
                .or_default()
                .insert(r.cwd.clone());
        }
        let checkout_paths_retained: BTreeMap<_, _> = paths
            .into_iter()
            .map(|(h, p)| (h, p.into_iter().collect()))
            .collect();
        let unverified_runs = runs
            .iter()
            .filter_map(|r| {
                self.unverified_archives.get(&r.id).map(|u| UnverifiedRun {
                    run_id: r.id.clone(),
                    run_name: r.display_name(),
                    recorded_session: u.recorded_session.clone(),
                    current_target: u.current_target.clone(),
                    probe: u.probe.clone(),
                })
            })
            .collect();
        let held_claims = runs
            .iter()
            .filter(|r| r.holds_ticket_claim())
            .filter_map(|r| match r.source_preview.as_ref().map(|p| &p.source) {
                Some(crate::planning::RunSource::Map { map_id, ticket, .. }) => Some(HeldClaim {
                    run_id: r.id.clone(),
                    map_id: map_id.clone(),
                    ticket: *ticket,
                }),
                _ => None,
            })
            .collect();
        // Bind the preview to all records affecting deletion or reference retention.
        // Host observations, ledger activity and unrelated status polling do not
        // invalidate it; changed shared attachments/provider evidence safely do.
        let bytes = serde_json::to_vec(&(
            target,
            &confirmation,
            &counts,
            &checkout_paths_retained,
            &unverified_runs,
            &held_claims,
            &projects,
            &workstreams,
            &runs,
            self.questions
                .iter()
                .filter(|q| s.runs.contains(&q.run_id))
                .collect::<Vec<_>>(),
            self.question_batches
                .iter()
                .filter(|b| s.runs.contains(&b.run_id))
                .collect::<Vec<_>>(),
            self.remote_answer_receipts
                .iter()
                .filter(|receipt| {
                    receipt.rsplit(':').next().is_some_and(|id| {
                        self.questions
                            .iter()
                            .any(|q| q.id == id && s.runs.contains(&q.run_id))
                    })
                })
                .collect::<Vec<_>>(),
            &self.artifact_data,
            &self.push_reports,
            &self.planning,
            &self.workflows,
        ))?;
        let revision = crate::sha256_hex(&bytes);
        Ok(Preview {
            unverified_runs,
            held_claims,
            target: target.clone(),
            confirmation,
            counts,
            checkout_paths_retained,
            revision,
        })
    }
    fn deletion_artifacts(&self, s: &Selection) -> BTreeSet<String> {
        self.artifact_data
            .attachments
            .iter()
            .filter(|a| s.attachment(&a.scope))
            .map(|a| a.artifact_id.clone())
            .chain(
                self.artifact_data
                    .reports
                    .iter()
                    .filter(|r| s.runs.contains(&r.run_id))
                    .map(|r| r.artifact_id.clone()),
            )
            .chain(
                self.artifact_data
                    .artifacts
                    .iter()
                    .filter(|a| a.source_runs.iter().any(|id| s.runs.contains(id)))
                    .map(|a| a.id.clone()),
            )
            .chain(
                self.artifact_data
                    .watches
                    .iter()
                    .filter(|w| s.projects.contains(&w.project_id))
                    .flat_map(|w| w.baselined_artifacts.iter().cloned()),
            )
            .chain(
                self.artifact_data
                    .attention
                    .iter()
                    .filter(|a| {
                        s.projects.contains(&a.project_id)
                            || a.workstream_id
                                .as_ref()
                                .is_some_and(|id| s.workstreams.contains(id))
                            || a.run_id.as_ref().is_some_and(|id| s.runs.contains(id))
                    })
                    .map(|a| a.artifact_id.clone()),
            )
            .collect()
    }
    fn remove_selected(&mut self, s: &Selection) {
        let candidates = self.deletion_artifacts(s);
        self.unverified_archives
            .retain(|id, _| !s.runs.contains(id));
        // Preserve the uniqueness high-water marks before dropping records.
        self.project_slug_tombstones.extend(
            self.projects
                .iter()
                .filter(|p| s.projects.contains(&p.id))
                .map(|p| p.slug.clone()),
        );
        for w in self
            .workstreams
            .iter()
            .filter(|w| s.workstreams.contains(&w.id))
        {
            self.workstream_slug_tombstones
                .entry(w.project_id.clone())
                .or_default()
                .insert(w.slug.clone());
        }
        for r in self.runs.iter().filter(|r| s.runs.contains(&r.id)) {
            let counter = self
                .run_kind_counters
                .entry(r.workstream_id.clone())
                .or_default()
                .entry(r.agent_kind)
                .or_default();
            *counter = (*counter).max(r.kind_number);
            self.retired_runs.insert(
                r.id.clone(),
                RetiredRun {
                    host: r.host.clone(),
                    spoke_id: r.spoke_id.clone(),
                    target: r.herdr_target.clone(),
                    remote_pending: r.host != crate::state::LOCAL_HOST && r.spoke_id.is_some(),
                },
            );
        }
        self.projects.retain(|p| !s.projects.contains(&p.id));
        self.workstreams.retain(|w| !s.workstreams.contains(&w.id));
        self.runs.retain(|r| !s.runs.contains(&r.id));
        // Herdr workspace bindings and create journals go with their project or
        // workstream, in this same commit. The workspaces themselves stay in
        // Herdr: Drover never closes them.
        let gone = |key: &crate::state::WorkspaceKey| {
            s.projects.contains(&key.project_id) || s.workstreams.contains(&key.workstream_id)
        };
        self.herdr_workspaces.retain(|b| !gone(&b.key));
        self.herdr_workspace_intents.retain(|i| !gone(&i.key));
        let question_ids: BTreeSet<_> = self
            .questions
            .iter()
            .filter(|q| s.runs.contains(&q.run_id))
            .map(|q| q.id.clone())
            .collect();
        self.remote_answer_receipts.retain(|receipt| {
            !receipt
                .rsplit(':')
                .next()
                .is_some_and(|id| question_ids.contains(id))
        });
        self.questions.retain(|q| !s.runs.contains(&q.run_id));
        self.question_batches
            .retain(|b| !s.runs.contains(&b.run_id));
        self.workflows
            .retain(|w| !s.projects.contains(&w.project_id));
        self.planning
            .maps
            .retain(|m| !s.projects.contains(&m.project_id));
        let retained_maps: BTreeSet<_> = self
            .planning
            .maps
            .iter()
            .map(|map| map.id.clone())
            .collect();
        self.planning
            .decisions
            .retain(|_, record| retained_maps.contains(&record.map_id));
        for map in &mut self.planning.maps {
            if map
                .default_workstream_id
                .as_ref()
                .is_some_and(|id| s.workstreams.contains(id))
            {
                map.default_workstream_id = None;
            }
        }
        self.planning
            .project_workstreams
            .retain(|p, w| !s.projects.contains(p) && !s.workstreams.contains(w));
        self.push_reports.retain(|r| {
            !s.runs.contains(&r.run_id)
                && !s.projects.contains(&r.project_id)
                && !s.workstreams.contains(&r.workstream_id)
        });
        let a = &mut self.artifact_data;
        a.attachments.retain(|a| !s.attachment(&a.scope));
        a.reports.retain(|r| !s.runs.contains(&r.run_id));
        a.attention.retain(|a| {
            !s.projects.contains(&a.project_id)
                && !a
                    .workstream_id
                    .as_ref()
                    .is_some_and(|id| s.workstreams.contains(id))
                && !a.run_id.as_ref().is_some_and(|id| s.runs.contains(id))
        });
        a.watches.retain(|w| !s.projects.contains(&w.project_id));
        for artifact in &mut a.artifacts {
            artifact.source_runs.retain(|id| !s.runs.contains(id));
        }
        let referenced: BTreeSet<_> = a
            .attachments
            .iter()
            .map(|a| a.artifact_id.as_str())
            .chain(a.reports.iter().map(|r| r.artifact_id.as_str()))
            .chain(a.attention.iter().map(|a| a.artifact_id.as_str()))
            .chain(
                a.watches
                    .iter()
                    .flat_map(|w| w.baselined_artifacts.iter().map(String::as_str)),
            )
            .chain(
                self.push_reports
                    .iter()
                    .flat_map(|p| p.evidence_artifacts.iter().map(String::as_str)),
            )
            .chain(
                self.runs
                    .iter()
                    .filter_map(|r| r.source_preview.as_ref())
                    .filter_map(|p| match &p.source {
                        crate::planning::RunSource::Document { artifact_id, .. } => {
                            Some(artifact_id.as_str())
                        }
                        _ => None,
                    }),
            )
            .collect();
        a.artifacts.retain(|a| {
            !candidates.contains(&a.id)
                || !a.source_runs.is_empty()
                || referenced.contains(a.id.as_str())
                || a.aliases.iter().any(|id| referenced.contains(id.as_str()))
        });
        let retained: BTreeSet<_> = a.artifacts.iter().map(|a| a.id.as_str()).collect();
        a.attention
            .retain(|a| retained.contains(a.artifact_id.as_str()));
    }
}
impl Store {
    pub fn delete_records(
        &mut self,
        expected: &Preview,
        confirmation: &str,
        checked_runs: &[Run],
    ) -> Result<()> {
        ensure!(
            confirmation == expected.confirmation,
            "Type the current slug or run name exactly to confirm deletion"
        );
        ensure!(
            &self.data.deletion_preview(&expected.target)? == expected,
            "Deletion preview changed; review a fresh preview"
        );
        ensure!(
            self.data.deletion_runs(&expected.target)? == checked_runs,
            "Run identities changed during deletion checks"
        );
        let s = self.data.deletion_selection(&expected.target)?;
        let previous = self.data.clone();
        self.data.remove_selected(&s);
        if let Err(error) = self.save() {
            self.data = previous;
            // A directory-sync failure may occur after rename. Restore the old
            // durable snapshot before permitting later capability retirement.
            if let Err(rollback) = self.save() {
                return Err(error.context(format!("Deletion persistence failed; restoring previous records also failed: {rollback:#}. Reopen state to reconcile before retrying")));
            }
            return Err(error.context("Deletion refused; previous records restored"));
        }
        Ok(())
    }
    pub(crate) fn complete_retirements(&mut self, ids: &[String]) -> Result<()> {
        let previous = self.data.clone();
        for id in ids {
            if let Some(r) = self.data.retired_runs.get_mut(id) {
                r.remote_pending = false;
            }
        }
        if let Err(error) = self.save() {
            self.data = previous;
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::{ArtifactGroup, ArtifactReference};
    use crate::state::{state_path, AgentKind, RunStatus};

    fn archive(s: &mut Store, target: &Target) {
        match target {
            Target::Run(id) => {
                s.set_run_archived(id, true, None).unwrap();
            }
            Target::Project(id) | Target::Workstream(id) => {
                let scope = if matches!(target, Target::Project(_)) {
                    crate::lifecycle::Scope::Project(id.clone())
                } else {
                    crate::lifecycle::Scope::Workstream(id.clone())
                };
                let runs = s.data.scope_runs(&scope).unwrap();
                s.set_scope_archived(&scope, true, &runs, &Default::default())
                    .unwrap();
            }
        }
    }
    fn delete(s: &mut Store, target: &Target) {
        let p = s.data.deletion_preview(target).unwrap();
        let runs = s.data.deletion_runs(target).unwrap();
        s.delete_records(&p, &p.confirmation, &runs).unwrap();
    }
    #[test]
    fn deleting_a_workstream_or_project_prunes_its_workspace_bindings_and_intents() {
        use crate::state::{WorkspaceBinding, WorkspaceIntent, WorkspaceKey};
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut store = Store::open(&path).unwrap();
        let project = store.create_project("P").unwrap();
        let first = store.create_workstream(&project.id, "First").unwrap();
        let second = store.create_workstream(&project.id, "Second").unwrap();
        let other = store.create_project("Other").unwrap();
        let other_ws = store.create_workstream(&other.id, "Kept").unwrap();
        let key = |p: &str, w: &str| WorkspaceKey {
            project_id: p.into(),
            workstream_id: w.into(),
            host: "local".into(),
            target: crate::herdr::HerdrTarget::tui("demo"),
        };
        for (p, w) in [
            (&project.id, &first.id),
            (&project.id, &second.id),
            (&other.id, &other_ws.id),
        ] {
            store.data.herdr_workspaces.push(WorkspaceBinding {
                key: key(p, w),
                workspace_id: format!("w-{w}"),
                token: format!("token-{w}"),
                created_ms: 1,
            });
            store.data.herdr_workspace_intents.push(WorkspaceIntent {
                key: key(p, w),
                request_id: "r".into(),
                token: format!("intent-{w}"),
                started_ms: 1,
                outcome_unknown: true,
            });
        }
        store.save().unwrap();
        for target in [
            Target::Workstream(first.id.clone()),
            Target::Project(project.id.clone()),
        ] {
            archive(&mut store, &target);
            delete(&mut store, &target);
            let reopened = Store::open(&path).unwrap();
            let gone = |w: &str| {
                reopened
                    .data
                    .herdr_workspaces
                    .iter()
                    .all(|b| b.key.workstream_id != w)
                    && reopened
                        .data
                        .herdr_workspace_intents
                        .iter()
                        .all(|i| i.key.workstream_id != w)
            };
            match &target {
                Target::Workstream(_) => {
                    assert!(gone(&first.id));
                    assert!(!gone(&second.id), "a sibling keeps its binding");
                }
                _ => {
                    assert!(gone(&second.id));
                    assert!(!gone(&other_ws.id), "another project keeps its binding");
                }
            }
        }
    }

    #[test]
    fn deletion_retains_exited_native_requests_and_unsettled_control_evidence() {
        use crate::run_controls::{Action, Attempt, Identity, Outcome};
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(state_path(dir.path())).unwrap();
        let project = store.create_project("P").unwrap();
        let workstream = store.create_workstream(&project.id, "W").unwrap();
        let run = store
            .create_run(&workstream.id, "claude", "/tmp", "demo")
            .unwrap();
        let target = Target::Run(run.id.clone());
        archive(&mut store, &target);
        store.data.runs[0].exited_ms = Some(1);
        store.data.runs[0].native_approval_pending = true;
        assert!(
            store.data.deletion_preview(&target).is_err(),
            "Exit does not erase a pending native request"
        );
        store.data.runs[0].exited_approval_dismissed_ms = Some(2);
        let preview = store.data.deletion_preview(&target).unwrap();
        let identity = Identity::of(&store.data.runs[0], "unverified".into());
        store.data.runs[0].control_actions.push(Attempt {
            request_id: "retained-input".into(),
            action: Action::Exit,
            identity,
            method: "/exit".into(),
            outcome: Outcome::Uncertain,
            at_ms: 1,
            detail: "Delivery unknown".into(),
            owner_confirmed_running_ms: None,
            observed_absent_ms: None,
            input_box_unverified: false,
        });
        assert!(store.data.deletion_preview(&target).is_err());
        let checked = store.data.deletion_runs(&target).unwrap();
        assert!(store
            .delete_records(&preview, &preview.confirmation, &checked)
            .is_err());
        assert_eq!(
            store.data.runs.len(),
            1,
            "Uncertain native input cannot be silently deleted"
        );
        assert!(
            store.data.runs[0].native_approval_pending,
            "Record-only dismissal preserves native history"
        );
    }

    #[test]
    fn batch_deletion_binds_private_receipts_and_purges_only_selected_runs() {
        use crate::state::{BatchAnswer, BatchQuestionInput, BatchSubmission};
        for scope in ["run", "workstream", "project"] {
            let dir = tempfile::tempdir().unwrap();
            let path = state_path(dir.path());
            let mut s = Store::open(&path).unwrap();
            let p = s.create_project("Selected project").unwrap();
            let w = s.create_workstream(&p.id, "Selected workstream").unwrap();
            let other_p = s.create_project("Other project").unwrap();
            let other_w = s
                .create_workstream(&other_p.id, "Other workstream")
                .unwrap();
            let run = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
            let other = s.create_run(&other_w.id, "claude", "/tmp", "demo").unwrap();
            let input = vec![BatchQuestionInput {
                text: "PRIVATE_BATCH_QUESTION".into(),
                choices: vec![],
                recommendation: None,
            }];
            let selected = s
                .ask_question_batch(&run.id, "ask-selected", input.clone())
                .unwrap();
            let retained = s
                .ask_question_batch(&other.id, "ask-retained", input)
                .unwrap();
            let submission = BatchSubmission {
                request_id: "answer-selected".into(),
                version: 1,
                answers: vec![BatchAnswer {
                    question_id: selected.questions[0].id.clone(),
                    answer: "PRIVATE_BATCH_ANSWER".into(),
                    note: Some("PRIVATE_BATCH_NOTE".into()),
                }],
                shared_note: Some("PRIVATE_BATCH_SHARED".into()),
            };
            s.answer_question_batch(&selected.batch.id, submission)
                .unwrap();
            s.confirm_delivery(&selected.questions[0].id).unwrap();
            let selected_receipt = format!("spoke:demo:{}", selected.questions[0].id);
            let retained_receipt = format!("spoke:demo:{}", retained.questions[0].id);
            s.data
                .remote_answer_receipts
                .extend([selected_receipt.clone(), retained_receipt.clone()]);
            let target = match scope {
                "run" => Target::Run(run.id.clone()),
                "workstream" => Target::Workstream(w.id.clone()),
                _ => Target::Project(p.id.clone()),
            };
            archive(&mut s, &target);
            let before = s.data.deletion_preview(&target).unwrap();
            let checked = s.data.deletion_runs(&target).unwrap();
            assert_eq!(before.counts.question_batches, 1);
            assert_eq!(before.counts.question_batch_submissions, 1);
            assert_eq!(before.counts.question_answer_receipts, 1);
            // Even receipt-only content changes invalidate the reviewed preview.
            s.data
                .question_batches
                .iter_mut()
                .find(|b| b.id == selected.batch.id)
                .unwrap()
                .submissions[0]
                .shared_note = Some("changed private receipt".into());
            assert!(s
                .delete_records(&before, &before.confirmation, &checked)
                .is_err());
            let before = s.data.deletion_preview(&target).unwrap();
            s.data.remote_answer_receipts.remove(&selected_receipt);
            assert!(s
                .delete_records(&before, &before.confirmation, &checked)
                .is_err());
            s.data
                .remote_answer_receipts
                .insert(selected_receipt.clone());
            delete(&mut s, &target);
            drop(s);
            let mut s = Store::open(&path).unwrap();
            assert!(s.question_batch(&run.id, &selected.batch.id).is_err());
            assert_eq!(s.data.question_batches, vec![retained.batch.clone()]);
            assert!(s.data.remote_answer_receipts.contains(&retained_receipt));
            assert!(!s.data.remote_answer_receipts.contains(&selected_receipt));
            assert!(s.data.retired_runs.contains_key(&run.id));
            let late_batch = crate::remote_mcp::RemoteEvent {
                sequence: 1,
                id: "late-batch-event".into(),
                run_id: run.id.clone(),
                emitted_ms: 1,
                instance: None,
                payload: crate::remote_mcp::RemotePayload::QuestionBatch {
                    view: selected.clone(),
                },
            };
            s.data
                .remote_event_ids
                .insert("spoke:late-batch-event".into());
            let before = s.data.clone();
            assert!(s.apply_remote_event("linux", "spoke", "demo", &late_batch).is_err(), "A delayed batch cannot bypass retired-run rejection through an existing event receipt");
            assert_eq!(s.data, before);
            assert!(s
                .ask_question_batch(&run.id, "delayed", retained.batch.input.clone())
                .is_err());
            let state = std::fs::read_to_string(&path).unwrap();
            for private in [
                "PRIVATE_BATCH_ANSWER",
                "PRIVATE_BATCH_NOTE",
                "PRIVATE_BATCH_SHARED",
                "changed private receipt",
            ] {
                assert!(!state.contains(private));
            }
            let ledger = std::fs::read_to_string(dir.path().join("ledger.jsonl")).unwrap();
            assert!(!ledger.contains("PRIVATE_BATCH"));
        }
    }

    #[test]
    fn deletion_is_bound_to_archived_descendants_current_names_and_shared_references() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(state_path(dir.path())).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let other = s.create_project("Other").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        s.update_run(&r.id, |r| {
            r.status = RunStatus::Running;
            r.source_request_id = Some("external-claim".into());
        })
        .unwrap();
        let shared = s
            .report_artifact(
                &r.id,
                "shared",
                ArtifactReference::Url {
                    url: "https://example.test/shared".into(),
                },
                Some(ArtifactGroup::Doc),
                "Shared",
                false,
            )
            .unwrap();
        s.attach_artifact(
            AttachmentScope::Project(other.id.clone()),
            None,
            Some(shared.id.clone()),
            None,
            "Shared",
        )
        .unwrap();
        let private = s
            .report_artifact(
                &r.id,
                "private",
                ArtifactReference::Url {
                    url: "https://example.test/private".into(),
                },
                Some(ArtifactGroup::Doc),
                "Private",
                false,
            )
            .unwrap();
        let target = Target::Project(p.id.clone());
        assert!(s.data.deletion_preview(&target).is_err());
        archive(&mut s, &target);
        let preview = s.data.deletion_preview(&target).unwrap();
        assert_eq!(preview.counts.shared_artifacts_retained, 1);
        assert_eq!(preview.counts.artifacts_forgotten, 1);
        let checked = s.data.deletion_runs(&target).unwrap();
        assert!(s.delete_records(&preview, "wrong", &checked).is_err());
        s.data
            .projects
            .iter_mut()
            .find(|p| p.id == other.id)
            .unwrap()
            .name = "Still shared".into();
        s.attach_artifact(
            AttachmentScope::Project(other.id.clone()),
            None,
            Some(private.id.clone()),
            None,
            "Now shared",
        )
        .unwrap();
        assert!(
            s.delete_records(&preview, &preview.confirmation, &checked)
                .is_err(),
            "new shared reference invalidates preview"
        );
        let p = s.data.deletion_preview(&target).unwrap();
        s.data.runs[0].archived_ms = None;
        assert!(
            s.delete_records(&p, &p.confirmation, &checked).is_err(),
            "unarchived child invalidates parent delete"
        );
        s.data.runs[0].archived_ms = Some(1);
        delete(&mut s, &target);
        assert!(s.data.runs.is_empty());
        assert!(s
            .data
            .artifact_data
            .artifacts
            .iter()
            .any(|a| a.id == shared.id));
        assert!(s
            .data
            .artifact_data
            .artifacts
            .iter()
            .any(|a| a.id == private.id));
        assert!(s.data.retired_runs.contains_key(&r.id));
        assert!(s.data.project_slug_tombstones.contains("p"));
        assert!(s.create_project_with_slug("P", Some("p")).is_err());
        assert!(s.report_status(&r.id, "late").is_err());
        assert!(s.ask_question(&r.id, "late?", &[]).is_err());
        assert!(s
            .report_artifact(
                &r.id,
                "late",
                ArtifactReference::Url {
                    url: "https://example.test/late".into()
                },
                None,
                "Late",
                false
            )
            .is_err());
        assert_eq!(s.data.artifact_data.artifacts.len(), 2);
        let events = s.ledger_events().unwrap();
        let e = events.iter().find(|e| e.kind == "run_deleted").unwrap();
        assert_eq!(e.run_id.as_ref(), Some(&r.id));
        assert!(
            e.run_name.is_none(),
            "deletion event never copies deleted run private values"
        );
    }
    #[test]
    fn refusal_lists_every_unarchived_and_pending_descendant_with_record_identity() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(state_path(dir.path())).unwrap();
        let p = s.create_project("Parent").unwrap();
        let a = s.create_workstream(&p.id, "First workstream").unwrap();
        let b = s.create_workstream(&p.id, "Second workstream").unwrap();
        let one = s.create_run(&a.id, "claude", "/tmp", "demo").unwrap();
        let two = s.create_run(&b.id, "claude", "/tmp", "demo").unwrap();
        s.data.runs[0].awaiting_owner = Some("trust_folder".into());
        let error = s
            .data
            .deletion_preview(&Target::Project(p.id.clone()))
            .unwrap_err();
        let blockers = &error.downcast_ref::<Blocked>().unwrap().0;
        for target in [
            Target::Project(p.id),
            Target::Workstream(a.id),
            Target::Workstream(b.id),
            Target::Run(one.id.clone()),
            Target::Run(two.id),
        ] {
            assert!(blockers.iter().any(|b| b.target == target), "{blockers:?}");
        }
        assert!(blockers
            .iter()
            .any(|b| b.target == Target::Run(one.id.clone())
                && b.reason.contains("pending approval")));
        assert!(blockers
            .iter()
            .all(|b| !b.name.is_empty() && !b.reason.is_empty()));
    }

    #[test]
    fn failed_delete_rolls_back_capabilities_and_restart_reserves_names_and_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s
            .create_named_run_on("local", &w.id, "claude", "/tmp", "demo", AgentKind::Review)
            .unwrap();
        archive(&mut s, &Target::Run(r.id.clone()));
        let target = Target::Run(r.id.clone());
        let preview = s.data.deletion_preview(&target).unwrap();
        let checked = s.data.deletion_runs(&target).unwrap();
        let before = s.data.clone();
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(s
            .delete_records(&preview, &preview.confirmation, &checked)
            .is_err());
        assert_eq!(s.data, before);
        assert!(s.data.retired_runs.is_empty());
        std::fs::remove_dir(path.with_extension("json.tmp")).unwrap();
        delete(&mut s, &target);
        drop(s);
        let mut s = Store::open(&path).unwrap();
        assert!(s.data.retired_runs.contains_key(&r.id));
        let next = s
            .create_named_run_on("local", &w.id, "claude", "/tmp", "demo", AgentKind::Review)
            .unwrap();
        assert_eq!(next.kind_number, 2);
        assert!(s.insert_run(r.clone()).is_err());
        archive(&mut s, &Target::Workstream(w.id.clone()));
        delete(&mut s, &Target::Workstream(w.id));
        assert!(s
            .create_workstream_with_slug(&p.id, "W", Some("w"))
            .is_err());
    }
    #[test]
    fn deleted_remote_run_rejects_delayed_import_even_if_event_was_seen() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(state_path(dir.path())).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        s.update_run(&r.id, |r| {
            r.host = "linux".into();
            r.spoke_id = Some("spoke".into());
        })
        .unwrap();
        archive(&mut s, &Target::Run(r.id.clone()));
        delete(&mut s, &Target::Run(r.id.clone()));
        let event = crate::remote_mcp::RemoteEvent {
            sequence: 1,
            id: "event_late".into(),
            run_id: r.id.clone(),
            emitted_ms: 1,
            instance: None,
            payload: crate::remote_mcp::RemotePayload::Status {
                completion_outcome: None,
                ticket_gate: None,
                message: "private late report".into(),
                completed: false,
            },
        };
        s.data.remote_event_ids.insert("spoke:event_late".into());
        assert!(s
            .apply_remote_event("linux", "spoke", "demo", &event)
            .is_err());
        assert!(s.data.runs.is_empty());
        assert!(s.data.retired_runs[&r.id].remote_pending);
        assert!(!serde_json::to_string(&s.data)
            .unwrap()
            .contains("private late report"));
    }
}
