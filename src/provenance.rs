//! Explicit agent push reports and separately attributed provider evidence.
//! This module records claims; it never executes git or changes a remote.
use crate::artifacts::{repository, ArtifactIdentity};
use crate::state::{now_ms, RunStatus, Store};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushReport {
    pub id: String,
    pub report_id: String,
    pub run_id: String,
    pub project_id: String,
    pub workstream_id: String,
    pub repository: String,
    pub reference: String,
    pub sha: Option<String>,
    pub reported_ms: u64,
    pub evidence_artifacts: BTreeSet<String>,
}
impl PushReport {
    /// Whether a report with these normalized fields is an exact retry of this one.
    fn repeats(&self, repository: &str, reference: &str, sha: Option<&str>) -> bool {
        self.repository == repository && self.reference == reference && self.sha.as_deref() == sha
    }
}
pub(crate) fn git_reference(reference: &str) -> Result<String> {
    anyhow::ensure!(
        (reference.starts_with("refs/heads/") || reference.starts_with("refs/tags/"))
            && reference.len() <= 255
            && !reference.ends_with('/')
            && !reference.ends_with('.')
            && !reference.ends_with(".lock")
            && !reference.contains("..")
            && !reference.contains("//")
            && !reference.contains("@{")
            && !reference
                .split('/')
                .any(|part| part.starts_with('.') || part.ends_with(".lock"))
            && !reference
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c)),
        "provide a full git branch or tag ref"
    );
    Ok(reference.into())
}
/// Shared preflight: invalid claims never enter an offline outbox.
pub(crate) fn validate_report(
    report_id: &str,
    raw_repository: &str,
    reference: &str,
    sha: Option<&str>,
) -> Result<(String, String, Option<String>)> {
    anyhow::ensure!(
        !report_id.is_empty() && report_id.len() <= 200 && !report_id.chars().any(char::is_control),
        "invalid push report ID"
    );
    let repository = repository(raw_repository)?;
    let reference = git_reference(reference)?;
    let sha = sha
        .map(|sha| -> Result<String> {
            anyhow::ensure!(
                matches!(sha.len(), 40 | 64) && sha.chars().all(|c| c.is_ascii_hexdigit()),
                "provide a full commit SHA when known"
            );
            Ok(sha.to_ascii_lowercase())
        })
        .transpose()?;
    Ok((repository, reference, sha))
}
impl Store {
    /// Whether `run_id` already reported exactly this push under `report_id`.
    pub(crate) fn push_reported(
        &self,
        run_id: &str,
        report_id: &str,
        raw_repository: &str,
        reference: &str,
        sha: Option<&str>,
    ) -> bool {
        validate_report(report_id, raw_repository, reference, sha).is_ok_and(
            |(repository, reference, sha)| {
                self.data.push_reports.iter().any(|p| {
                    p.run_id == run_id
                        && p.report_id == report_id
                        && p.repeats(&repository, &reference, sha.as_deref())
                })
            },
        )
    }
    pub fn report_push(
        &mut self,
        run_id: &str,
        report_id: &str,
        raw_repository: &str,
        reference: &str,
        sha: Option<&str>,
    ) -> Result<PushReport> {
        self.report_push_at(run_id, report_id, raw_repository, reference, sha, now_ms())
    }
    /// `reported_ms` is when the run reported, which for a relayed report is
    /// before the hub hears of it.
    pub(crate) fn report_push_at(
        &mut self,
        run_id: &str,
        report_id: &str,
        raw_repository: &str,
        reference: &str,
        sha: Option<&str>,
        reported_ms: u64,
    ) -> Result<PushReport> {
        let (repository, reference, sha) =
            validate_report(report_id, raw_repository, reference, sha)?;
        self.artifact_transaction(|s| {
            let run=s.data.runs.iter().find(|r|r.id==run_id).context("unknown reporting run")?;
            anyhow::ensure!(run.status!=RunStatus::Failed,"run did not start");
            if let Some(report)=s.data.push_reports.iter().find(|p|p.run_id==run_id && p.report_id==report_id) {
                anyhow::ensure!(report.repeats(&repository,&reference,sha.as_deref()),"push report ID already belongs to another payload");
                return Ok(report.clone());
            }
            let workstream=s.data.workstreams.iter().find(|w|w.id==run.workstream_id).context("unknown workstream")?;
            let evidence_artifacts=s.data.artifact_data.artifacts.iter().filter(|a|matches!(&a.identity,ArtifactIdentity::PullRequest {repository:repo,..} if repo==&repository) && a.github.as_ref().is_some_and(|p|sha.as_deref()==Some(p.head_sha.as_str()))).map(|a|a.id.clone()).collect();
            let report=PushReport {id:format!("push_{}",crate::random_hex(12)),report_id:report_id.into(),run_id:run_id.into(),project_id:workstream.project_id.clone(),workstream_id:workstream.id.clone(),repository,reference,sha,reported_ms,evidence_artifacts};
            s.data.push_reports.push(report.clone());Ok(report)
        })
    }
    pub(crate) fn observe_push_evidence(&mut self, repository: &str, sha: &str, artifact_id: &str) {
        for report in &mut self.data.push_reports {
            if report.repository == repository && report.sha.as_deref() == Some(sha) {
                report.evidence_artifacts.insert(artifact_id.into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::{ProjectTarget, PullObservation, PullUpdate, SyncResult};
    fn observation(project: &str, sha: &str) -> SyncResult {
        SyncResult {
            cut_short: false,
            watches: vec![],
            pulls: vec![PullUpdate {
                repository: "example/repo".into(),
                number: 1,
                title: "PR".into(),
                observation: Ok(PullObservation {
                    state: "open".into(),
                    closed_ms: None,
                    author: "owner".into(),
                    head_sha: sha.into(),
                    head: None,
                    requested_reviewers: BTreeSet::new(),
                    changes_requested_reviews: BTreeSet::new(),
                    approved_reviews: BTreeSet::new(),
                    failing_required_checks: BTreeSet::new(),
                    pending_required_checks: BTreeSet::new(),
                    required_checks_known: true,
                    check_access_error: false,
                    observable_required_checks: BTreeSet::new(),
                    check_baseline: crate::github::CheckBaseline::default(),
                    open_threads: None,
                    threads_unavailable: false,
                }),
                projects: vec![ProjectTarget {
                    project_id: project.into(),
                    owner_login: "owner".into(),
                    discovered: true,
                    watch_id: None,
                }],
            }],
        }
    }
    fn observe(s: &mut Store, project: &str, sha: &str) {
        s.apply_github(observation(project, sha)).unwrap();
    }
    #[test]
    fn explicit_push_reports_replay_once_and_provider_sha_is_only_linked_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        let sha = "a".repeat(40);
        observe(&mut s, &p.id, &"b".repeat(40));
        assert!(s.data.push_reports.is_empty());
        assert!(s
            .ledger_events()
            .unwrap()
            .iter()
            .all(|e| e.kind != "push_reported"));
        let report = s
            .report_push(
                &r.id,
                "PRIVATE_CLIENT_REPORT_ID",
                "example/repo",
                "refs/heads/feature",
                Some(&sha),
            )
            .unwrap();
        assert!(report.evidence_artifacts.is_empty());
        let count = s.ledger_events().unwrap().len();
        s.report_push(
            &r.id,
            "PRIVATE_CLIENT_REPORT_ID",
            "example/repo",
            "refs/heads/feature",
            Some(&sha),
        )
        .unwrap();
        assert_eq!(s.ledger_events().unwrap().len(), count);
        assert!(s
            .report_push(
                &r.id,
                "PRIVATE_CLIENT_REPORT_ID",
                "example/repo",
                "refs/heads/other",
                Some(&sha)
            )
            .is_err());
        assert!(s
            .report_push(
                &r.id,
                "bad",
                "https://secret:PRIVATE_TOKEN@github.com/example/repo",
                "refs/heads/feature",
                Some(&sha)
            )
            .is_err());
        observe(&mut s, &p.id, &sha);
        let events = s.ledger_events().unwrap();
        let claim = events.iter().find(|e| e.kind == "push_reported").unwrap();
        let evidence = events.iter().find(|e| e.kind == "push_evidence").unwrap();
        assert_eq!(claim.actor, format!("run:{}", r.id));
        assert_eq!(evidence.actor, "github");
        assert_eq!(
            claim.push.as_ref().unwrap().report_id,
            evidence.push.as_ref().unwrap().report_id
        );
        assert_eq!(evidence.run_id.as_ref(), Some(&r.id));
        assert_eq!(evidence.workstream_id.as_ref(), Some(&w.id));
        let serialized = std::fs::read_to_string(s.ledger_path()).unwrap();
        assert!(!serialized.contains("PRIVATE_TOKEN"));
        assert!(!serialized.contains("PRIVATE_CLIENT_REPORT_ID"));
        drop(s);
        let mut s = Store::open(&path).unwrap();
        let count = s.ledger_events().unwrap().len();
        s.report_push(
            &r.id,
            "PRIVATE_CLIENT_REPORT_ID",
            "example/repo",
            "refs/heads/feature",
            Some(&sha),
        )
        .unwrap();
        observe(&mut s, &p.id, &sha);
        assert_eq!(s.ledger_events().unwrap().len(), count);
    }
    #[test]
    fn failed_push_save_rolls_back_report_and_provider_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        let tmp = path.with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        let sha = "a".repeat(40);
        assert!(s
            .report_push(
                &r.id,
                "report",
                "example/repo",
                "refs/heads/feature",
                Some(&sha)
            )
            .is_err());
        assert!(s.data.push_reports.is_empty());
        std::fs::remove_dir(&tmp).unwrap();
        s.report_push(
            &r.id,
            "report",
            "example/repo",
            "refs/heads/feature",
            Some(&sha),
        )
        .unwrap();
        assert_eq!(s.data.push_reports.len(), 1);
        std::fs::create_dir(&tmp).unwrap();
        assert!(s.apply_github(observation(&p.id, &sha)).is_err());
        assert!(s.data.push_reports[0].evidence_artifacts.is_empty());
        assert!(s.data.artifact_data.artifacts.is_empty());
        std::fs::remove_dir(&tmp).unwrap();
        observe(&mut s, &p.id, &sha);
        assert_eq!(s.data.push_reports[0].evidence_artifacts.len(), 1);
    }
    #[test]
    fn absent_sha_keeps_explicit_attribution_without_inferred_commit_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let run = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        let report = s
            .report_push(
                &run.id,
                "PRIVATE_NO_SHA",
                "example/repo",
                "refs/heads/feature",
                None,
            )
            .unwrap();
        assert!(report.sha.is_none());
        observe(&mut s, &p.id, &"a".repeat(40));
        assert!(s.data.push_reports[0].evidence_artifacts.is_empty());
        let events = s.ledger_events().unwrap();
        let entry = events.iter().find(|e| e.kind == "push_reported").unwrap();
        assert_eq!(entry.run_id.as_ref(), Some(&run.id));
        assert_eq!(entry.workstream_id.as_ref(), Some(&w.id));
        assert!(entry.push.as_ref().unwrap().sha.is_none());
        assert!(events.iter().all(|e| e.kind != "push_evidence"));
        assert!(!std::fs::read_to_string(s.ledger_path())
            .unwrap()
            .contains("PRIVATE_NO_SHA"));
        drop(s);
        let mut s = Store::open(&path).unwrap();
        let count = s.ledger_events().unwrap().len();
        s.report_push(
            &run.id,
            "PRIVATE_NO_SHA",
            "example/repo",
            "refs/heads/feature",
            None,
        )
        .unwrap();
        assert_eq!(s.ledger_events().unwrap().len(), count);
        assert!(s
            .report_push(
                &run.id,
                "PRIVATE_NO_SHA",
                "example/repo",
                "refs/heads/feature",
                Some(&"a".repeat(40))
            )
            .is_err());
    }
}
