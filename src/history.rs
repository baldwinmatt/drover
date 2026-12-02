//! Workstream-only, private-text-free presentation of the existing ledger.
use crate::ledger::LedgerEvent;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const DAY_MS: u64 = 86_400_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HistoryStatus {
    Ready,
    Missing,
    Incomplete,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkstreamHistory {
    pub status: HistoryStatus,
    pub message: Option<String>,
    pub entries: Vec<HistoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: String,
    pub at_ms: u64,
    pub label: String,
    /// Reports are one entry per UTC calendar day, positioned at the latest report.
    pub report_count: Option<usize>,
    pub run_ids: BTreeSet<String>,
    pub artifact_ids: BTreeSet<String>,
    /// Preserve ledger append order when multiple events share one millisecond.
    #[serde(skip)]
    order: usize,
}

/// History availability is independent of the durable state and live owner controls.
pub fn read(
    path: &Path,
    deleted: &BTreeSet<String>,
    project_id: &str,
    workstream_id: &str,
) -> WorkstreamHistory {
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return WorkstreamHistory {
                status: HistoryStatus::Missing,
                message: Some("History is unavailable because the ledger is missing. Current workstream state is still available.".into()),
                entries: vec![],
            };
        }
        Err(_) => return unavailable(),
    };
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return unavailable();
    }
    let mut text = String::new();
    if file.read_to_string(&mut text).is_err() {
        return unavailable();
    }
    let mut events = vec![];
    let mut incomplete = false;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        match serde_json::from_str::<LedgerEvent>(line) {
            Ok(event) => events.push(event),
            Err(_) => incomplete = true,
        }
    }
    WorkstreamHistory {
        status: if incomplete {
            HistoryStatus::Incomplete
        } else {
            HistoryStatus::Ready
        },
        message: incomplete.then(|| {
            "Some ledger entries could not be read. Showing the complete readable history entries."
                .into()
        }),
        entries: project(events, deleted, project_id, workstream_id),
    }
}

fn unavailable() -> WorkstreamHistory {
    WorkstreamHistory {
        status: HistoryStatus::Unavailable,
        message: Some(
            "History could not be read. Current workstream state is still available.".into(),
        ),
        entries: vec![],
    }
}

fn project(
    events: Vec<LedgerEvent>,
    deleted: &BTreeSet<String>,
    project_id: &str,
    workstream_id: &str,
) -> Vec<HistoryEntry> {
    let mut seen = BTreeSet::new();
    let mut entries = vec![];
    let mut reports: BTreeMap<u64, HistoryEntry> = BTreeMap::new();
    for (order, event) in events.into_iter().enumerate() {
        if event.project_id.as_deref() != Some(project_id)
            || event.workstream_id.as_deref() != Some(workstream_id)
            || deleted.contains(&event.id)
            || !seen.insert(event.id.clone())
        {
            continue;
        }
        if matches!(
            event.kind.as_str(),
            "status_reported" | "artifact_reported" | "push_reported"
        ) {
            let day = event.at_ms / DAY_MS;
            let entry = reports.entry(day).or_insert_with(|| HistoryEntry {
                id: format!("reports:{day}"),
                at_ms: event.at_ms,
                label: "Reports".into(),
                report_count: Some(0),
                run_ids: BTreeSet::new(),
                artifact_ids: BTreeSet::new(),
                order,
            });
            if event.at_ms >= entry.at_ms {
                entry.order = order;
            }
            entry.at_ms = entry.at_ms.max(event.at_ms);
            *entry.report_count.as_mut().unwrap() += 1;
            entry.run_ids.extend(event.run_id);
            entry.artifact_ids.extend(event.artifact_id);
        } else {
            entries.push(HistoryEntry {
                label: label(&event).into(),
                id: event.id,
                at_ms: event.at_ms,
                report_count: None,
                run_ids: event.run_id.into_iter().collect(),
                artifact_ids: event.artifact_id.into_iter().collect(),
                order,
            });
        }
    }
    entries.extend(reports.into_values());
    entries.sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then_with(|| b.order.cmp(&a.order)));
    entries
}

/// Never render arbitrary outcome, reference, or actor text from the ledger.
fn label(event: &LedgerEvent) -> &'static str {
    match event.kind.as_str() {
        "workstream_created" => "Workstream created",
        "run_launched" => "Run launched",
        "run_adopted" => "Run adopted",
        "run_outcome" => match event.outcome.as_deref() {
            Some("running") => "Run is running",
            Some("failed") => "Run failed to launch",
            Some("unknown") => "Run outcome is unknown",
            _ => "Run outcome changed",
        },
        "run_moved" => "Run moved into this workstream",
        "question_asked" => "Agent question asked",
        "question_answered" => "Agent question answered",
        "answer_delivered" => "Answer delivered",
        "artifact_attached" => "Artifact attached",
        "artifact_detached" => "Artifact detached",
        "artifact_identity_reconciled" => "Artifact identity reconciled",
        "pr_handoff" => "PR handed off",
        "attention_acknowledged" if event.outcome.as_deref() == Some("handoff") => {
            "PR handoff acknowledged"
        }
        "attention_acknowledged" => "PR attention acknowledged",
        "github_attention" => "PR needs attention",
        "github_observed" => "PR observation updated",
        "push_evidence" => "Push evidence observed",
        "native_decision" => "Native approval outcome updated",
        "priority_changed" => match event.outcome.as_deref() {
            Some("now") => "Priority changed to now",
            Some("next") => "Priority changed to next",
            Some("later") => "Priority changed to later",
            Some("parked") => "Priority changed to parked",
            _ => "Priority changed",
        },
        _ => "Recorded workstream activity",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str, kind: &str, at_ms: u64) -> LedgerEvent {
        LedgerEvent {
            push: None,
            id: id.into(),
            kind: kind.into(),
            at_ms,
            actor: "PRIVATE_ACTOR".into(),
            project_id: Some("p".into()),
            project_name: Some("PRIVATE_PROJECT".into()),
            workstream_id: Some("w".into()),
            workstream_name: Some("PRIVATE_WORKSTREAM".into()),
            run_id: Some("run1".into()),
            artifact_id: None,
            reference: Some("PRIVATE_REFERENCE".into()),
            outcome: Some("PRIVATE_QUESTION_OR_ANSWER".into()),
        }
    }

    #[test]
    fn projects_only_attributed_events_and_groups_reports_by_utc_day() {
        let mut wrong_project = event("wrong-project", "run_launched", 999);
        wrong_project.project_id = Some("other".into());
        let mut other_workstream = event("other-ws", "question_asked", 999);
        other_workstream.workstream_id = Some("other".into());
        let mut artifact = event("artifact-report", "artifact_reported", DAY_MS - 1);
        artifact.artifact_id = Some("artifact1".into());
        let events = vec![
            event("asked", "question_asked", 2),
            event("deleted", "question_answered", 9),
            event("report", "status_reported", 3),
            event("report", "status_reported", 3),
            artifact,
            event("next-day", "push_reported", DAY_MS),
            event("answer", "question_answered", DAY_MS + 1),
            wrong_project,
            other_workstream,
        ];
        let entries = project(events, &BTreeSet::from(["deleted".into()]), "p", "w");
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].label, "Agent question answered");
        assert_eq!(entries[1].report_count, Some(1));
        assert_eq!(entries[2].report_count, Some(2));
        assert!(entries[2].artifact_ids.contains("artifact1"));
        assert!(entries[2].run_ids.contains("run1"));
        assert_eq!(entries[3].label, "Agent question asked");
        assert!(!serde_json::to_string(&entries).unwrap().contains("PRIVATE"));
    }

    #[test]
    fn missing_corrupt_partial_and_nonregular_history_are_explicit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        assert_eq!(
            read(&path, &BTreeSet::new(), "p", "w").status,
            HistoryStatus::Missing
        );
        let line = serde_json::to_string(&event("complete", "run_adopted", 1)).unwrap();
        std::fs::write(&path, format!("{line}\n{{\"unfinished\":")).unwrap();
        let history = read(&path, &BTreeSet::new(), "p", "w");
        assert_eq!(history.status, HistoryStatus::Incomplete);
        assert_eq!(history.entries.len(), 1);
        std::fs::write(&path, format!("not json\n{line}\n")).unwrap();
        let history = read(&path, &BTreeSet::new(), "p", "w");
        assert_eq!(history.status, HistoryStatus::Incomplete);
        assert_eq!(history.entries.len(), 1);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(
            read(&path, &BTreeSet::new(), "p", "w").status,
            HistoryStatus::Unavailable
        );
        std::fs::remove_dir(&path).unwrap();
        assert!(std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success());
        assert_eq!(
            read(&path, &BTreeSet::new(), "p", "w").status,
            HistoryStatus::Unavailable
        );
    }

    #[test]
    fn equal_timestamps_keep_newest_ledger_append_first() {
        let entries = project(
            vec![
                event("z-first", "run_launched", 5),
                event("a-last", "question_asked", 5),
            ],
            &BTreeSet::new(),
            "p",
            "w",
        );
        assert_eq!(entries[0].id, "a-last");
    }
}
