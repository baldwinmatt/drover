//! Scope lifecycle transactions. Native absence is checked by the daemon first;
//! this module validates descendants again and commits one durable state change.
use crate::state::{now_ms, QuestionStatus, Run, StateData, Store};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Archive {
    pub at_ms: u64,
    pub action_id: String,
    /// The ancestor action responsible for this archive, if any.
    pub cascade: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Scope {
    Project(String),
    Workstream(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveBlocker {
    pub run_id: String,
    pub reason: String,
}

impl StateData {
    pub fn ensure_active_project(&self, id: &str) -> Result<()> {
        let p = self
            .projects
            .iter()
            .find(|p| p.id == id)
            .context("unknown project")?;
        ensure!(p.archive.is_none(), "Restore the archived project first");
        Ok(())
    }
    pub fn ensure_active_workstream(&self, id: &str) -> Result<()> {
        let w = self
            .workstreams
            .iter()
            .find(|w| w.id == id)
            .context("unknown workstream")?;
        self.ensure_active_project(&w.project_id)?;
        ensure!(w.archive.is_none(), "Restore the archived workstream first");
        Ok(())
    }
    pub fn scope_workstreams(&self, scope: &Scope) -> Result<BTreeSet<String>> {
        Ok(match scope {
            Scope::Project(id) => {
                ensure!(self.projects.iter().any(|p| p.id == *id), "unknown project");
                self.workstreams
                    .iter()
                    .filter(|w| w.project_id == *id)
                    .map(|w| w.id.clone())
                    .collect()
            }
            Scope::Workstream(id) => {
                ensure!(
                    self.workstreams.iter().any(|w| w.id == *id),
                    "unknown workstream"
                );
                [id.clone()].into()
            }
        })
    }
    pub fn scope_runs(&self, scope: &Scope) -> Result<Vec<Run>> {
        let ids = self.scope_workstreams(scope)?;
        Ok(self
            .runs
            .iter()
            .filter(|r| ids.contains(&r.workstream_id))
            .cloned()
            .collect())
    }
    pub fn archive_pending_blockers(&self, runs: &[Run], anyway: bool) -> Vec<ArchiveBlocker> {
        self.archive_pending_blockers_with(runs, anyway, &Default::default())
    }

    /// `unverified` names runs the owner acknowledged as unverifiable: only
    /// they skip the "Gone is not finished" guard. Questions, approvals and
    /// uncertain input still block them, and every other run keeps `anyway`.
    pub fn archive_pending_blockers_with(
        &self,
        runs: &[Run],
        anyway: bool,
        unverified: &std::collections::BTreeMap<String, crate::state::UnverifiedArchive>,
    ) -> Vec<ArchiveBlocker> {
        runs.iter()
            .filter_map(|r| {
                let anyway = anyway || unverified.contains_key(&r.id);
                let reason = if r.pending_native_approval()
                    || r.awaiting_owner.is_some()
                    || r.controls_unsettled()
                    || !r.unacknowledged_input_ids().is_empty()
                    || self.unresolved_prompt(&r.id)
                {
                    Some("Resolve pending approval or uncertain input")
                } else if self
                    .questions
                    .iter()
                    .any(|q| q.run_id == r.id && q.status != QuestionStatus::Delivered)
                {
                    Some("Answer pending questions and deliver saved answers")
                } else if r.archived_ms.is_none() && r.completed_ms.is_none() && !anyway {
                    Some("Gone is not finished; choose Archive anyway")
                } else {
                    None
                };
                reason.map(|reason| ArchiveBlocker {
                    run_id: r.id.clone(),
                    reason: reason.into(),
                })
            })
            .collect()
    }

    pub fn scope_archive(&self, scope: &Scope) -> Result<Option<&Archive>> {
        Ok(match scope {
            Scope::Project(id) => self
                .projects
                .iter()
                .find(|p| p.id == *id)
                .context("unknown project")?
                .archive
                .as_ref(),
            Scope::Workstream(id) => self
                .workstreams
                .iter()
                .find(|w| w.id == *id)
                .context("unknown workstream")?
                .archive
                .as_ref(),
        })
    }
}

impl Store {
    /// `checked_runs` binds the transaction to the native absence checks. A new
    /// descendant or a changed conversation invalidates the entire operation.
    pub fn set_scope_archived(
        &mut self,
        scope: &Scope,
        archived: bool,
        anyway: bool,
        checked_runs: &[Run],
    ) -> Result<()> {
        self.set_scope_archived_unverified(
            scope,
            archived,
            anyway,
            checked_runs,
            &Default::default(),
        )
    }

    /// `unverified` marks runs the owner archived without verifying their process,
    /// keyed by run ID. Other runs archived here are verified, so their mark clears.
    pub fn set_scope_archived_unverified(
        &mut self,
        scope: &Scope,
        archived: bool,
        anyway: bool,
        checked_runs: &[Run],
        unverified: &std::collections::BTreeMap<String, crate::state::UnverifiedArchive>,
    ) -> Result<()> {
        let existing = self.data.scope_archive(scope)?.cloned();
        if let Scope::Workstream(id) = scope {
            let w = self.data.workstreams.iter().find(|w| w.id == *id).unwrap();
            self.data.ensure_active_project(&w.project_id)?;
        }
        if existing.is_some() == archived {
            return Ok(());
        }
        let ids = self.data.scope_workstreams(scope)?;
        if archived {
            let runs = self.data.scope_runs(scope)?;
            ensure!(
                runs == checked_runs,
                "Descendants changed during archive verification; refresh and reconcile first"
            );
            let blockers = self
                .data
                .archive_pending_blockers_with(&runs, anyway, unverified);
            ensure!(
                blockers.is_empty(),
                "Archive blocked: {}",
                blockers
                    .iter()
                    .map(|b| format!("{}: {}", b.run_id, b.reason))
                    .collect::<Vec<_>>()
                    .join("; ")
            );
        }
        let previous = self.data.clone();
        let action = existing
            .as_ref()
            .map(|a| a.action_id.clone())
            .unwrap_or_else(|| format!("archive_{}", crate::random_hex(12)));
        let stamp = Archive {
            at_ms: now_ms(),
            action_id: action.clone(),
            cascade: None,
        };
        if let Scope::Project(id) = scope {
            self.data
                .projects
                .iter_mut()
                .find(|p| p.id == *id)
                .unwrap()
                .archive = archived.then(|| stamp.clone());
        }
        for w in self
            .data
            .workstreams
            .iter_mut()
            .filter(|w| ids.contains(&w.id))
        {
            let direct = matches!(scope, Scope::Workstream(id) if *id == w.id);
            if archived && w.archive.is_none() {
                w.archive = Some(Archive {
                    cascade: (!direct).then(|| action.clone()),
                    ..stamp.clone()
                });
            } else if !archived
                && (direct
                    || w.archive
                        .as_ref()
                        .is_some_and(|a| a.cascade.as_ref() == Some(&action)))
            {
                w.archive = None;
            }
        }
        let mut marks = Vec::new();
        for r in self
            .data
            .runs
            .iter_mut()
            .filter(|r| ids.contains(&r.workstream_id))
        {
            if archived && r.archived_ms.is_none() {
                r.archived_ms = Some(stamp.at_ms);
                r.archive_cascade = Some(action.clone());
                marks.push((r.id.clone(), unverified.get(&r.id).cloned()));
            } else if !archived && r.archive_cascade.as_ref() == Some(&action) {
                r.archived_ms = None;
                r.archive_cascade = None;
            }
        }
        for (id, mark) in marks {
            match mark {
                Some(mark) => self.data.unverified_archives.insert(id, mark),
                None => self.data.unverified_archives.remove(&id),
            };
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
    use crate::state::{state_path, RunStatus};

    fn archive(s: &mut Store, scope: &Scope) {
        let runs = s.data.scope_runs(scope).unwrap();
        s.set_scope_archived(scope, true, true, &runs).unwrap();
    }
    #[test]
    fn an_unknown_owner_prompt_blocks_scope_archive_until_dismissed() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(state_path(dir.path())).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let run = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        let now = crate::state::now_ms();
        s.data.deliveries.push(crate::state::Delivery {
            request_id: "unknown-1".into(),
            run_id: run.id.clone(),
            origin: crate::state::DeliveryOrigin::Owner,
            state: crate::state::DeliveryState::Unknown,
            content: "body".into(),
            content_hash: "h".into(),
            salt: String::new(),
            created_ms: now,
            updated_ms: now,
            detail: String::new(),
            dismissed_ms: None,
        });
        let scope = Scope::Workstream(w.id.clone());
        let runs = s.data.scope_runs(&scope).unwrap();
        assert_eq!(s.data.archive_pending_blockers(&runs, true).len(), 1);
        assert!(s.set_scope_archived(&scope, true, true, &runs).is_err());
        assert!(s.data.workstreams[0].archive.is_none());
        s.data.deliveries[0].dismissed_ms = Some(1);
        s.set_scope_archived(&scope, true, true, &runs).unwrap();
    }
    #[test]
    fn nested_cascades_restore_only_their_children_and_persist_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let a = s.create_workstream(&p.id, "A").unwrap();
        let b = s.create_workstream(&p.id, "B").unwrap();
        let individual = s.create_run(&a.id, "claude", "/tmp", "demo").unwrap();
        let cascading = s.create_run(&b.id, "claude", "/tmp", "demo").unwrap();
        s.set_run_archived(&individual.id, true, true).unwrap();
        archive(&mut s, &Scope::Workstream(a.id.clone()));
        let nested = s.data.workstreams[0].archive.clone();
        archive(&mut s, &Scope::Project(p.id.clone()));
        assert_eq!(s.data.workstreams[0].archive, nested);
        assert!(s
            .set_scope_archived(&Scope::Workstream(a.id.clone()), false, false, &[])
            .is_err());
        assert!(s.set_run_archived(&cascading.id, false, false).is_err());
        assert!(s.create_workstream(&p.id, "No").is_err());
        assert!(s.create_run(&b.id, "claude", "/tmp", "demo").is_err());
        drop(s);
        let mut s = Store::open(&path).unwrap();
        s.set_scope_archived(&Scope::Project(p.id), false, false, &[])
            .unwrap();
        assert_eq!(s.data.workstreams[0].archive, nested);
        assert!(s.data.workstreams[1].archive.is_none());
        assert!(s.data.runs[0].archived_ms.is_some());
        assert!(s.data.runs[1].archived_ms.is_none());
        s.set_scope_archived(&Scope::Workstream(a.id), false, false, &[])
            .unwrap();
        assert!(
            s.data.runs[0].archived_ms.is_some(),
            "individual archive retained"
        );
        assert_eq!(s.data.runs[1].id, cascading.id);
    }
    #[test]
    fn changed_descendants_pending_answers_and_failed_save_roll_back_whole_scope() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let scope = Scope::Project(p.id);
        let stale = s.data.scope_runs(&scope).unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        s.update_run(&r.id, |r| r.status = RunStatus::Running)
            .unwrap();
        assert!(s.set_scope_archived(&scope, true, true, &stale).is_err());
        let checked = s.data.scope_runs(&scope).unwrap();
        let q = s.ask_question(&r.id, "Owner?", &[]).unwrap();
        assert!(s.set_scope_archived(&scope, true, true, &checked).is_err());
        s.answer_question(&q.id, "yes").unwrap();
        assert!(s.set_scope_archived(&scope, true, true, &checked).is_err());
        s.confirm_delivery(&q.id).unwrap();
        let before = s.data.clone();
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(s.set_scope_archived(&scope, true, true, &checked).is_err());
        assert_eq!(s.data, before);
        std::fs::remove_dir(path.with_extension("json.tmp")).unwrap();
        archive(&mut s, &scope);
        assert_eq!(s.data.questions, before.questions);
        assert_eq!(s.data.planning, before.planning);
        let archived = s.data.clone();
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(s.set_scope_archived(&scope, false, false, &[]).is_err());
        assert_eq!(
            s.data, archived,
            "failed restore rolls back all descendants"
        );
        std::fs::remove_dir(path.with_extension("json.tmp")).unwrap();
        assert!(s
            .ledger_events()
            .unwrap()
            .iter()
            .any(|e| e.kind == "project_archived"));
    }
}
