//! Ledger-only project outline. It never reads or replaces private daemon state.
use crate::ledger::LedgerEvent;
use anyhow::{ensure, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Default, Serialize)]
pub struct Outline {
    pub projects: BTreeMap<String, Project>,
    pub events: usize,
    pub skipped_records: usize,
    pub limitation: &'static str,
}
#[derive(Default, Serialize)]
pub struct Project {
    pub names: BTreeSet<String>,
    pub workstreams: BTreeMap<String, Workstream>,
    pub references: BTreeSet<String>,
}
#[derive(Default, Serialize)]
pub struct Workstream {
    pub names: BTreeSet<String>,
    pub runs: BTreeSet<String>,
    pub references: BTreeSet<String>,
}
pub fn recover(path: &Path) -> Result<Outline> {
    ensure!(path.is_file(), "surviving ledger must be a regular file");
    let ledger = crate::ledger::read_with_count(path)?;
    let mut result = outline(ledger.events);
    result.skipped_records = ledger.skipped_records;
    Ok(result)
}
fn outline(events: Vec<LedgerEvent>) -> Outline {
    let mut result = Outline {
        limitation: "Best-effort outline from surviving valid ledger records. Names and references are historical evidence, not live identity. Missing state, sessions, answers and source files are not restored. An incomplete final record is skipped; malformed complete records are skipped with line-number diagnostics. No reference is fetched.",
        ..Outline::default()
    };
    let mut seen = BTreeSet::new();
    for e in events {
        if !seen.insert(e.id) {
            continue;
        }
        result.events += 1;
        let Some(id) = e.project_id else { continue };
        let project = result.projects.entry(id).or_default();
        project.names.extend(e.project_name);
        // Only already sanitized public URL references anchor recovery. Do not
        // recover host paths or credential-bearing URLs from arbitrary files.
        let reference = e.reference.and_then(|r| public_reference(&r));
        project.references.extend(reference.clone());
        if let Some(id) = e.workstream_id {
            let ws = project.workstreams.entry(id).or_default();
            ws.names.extend(e.workstream_name);
            ws.runs.extend(e.run_id);
            ws.references.extend(reference);
        }
    }
    result
}
fn public_reference(value: &str) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn published_pr_survives_a_torn_multibyte_final_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        let valid = serde_json::json!({"id":"pr","at_ms":1,"kind":"artifact_reported","actor":"agent","project_id":"p","project_name":"Synthetic","workstream_id":"w","workstream_name":"Released","run_id":"run","artifact_id":"a","reference":"https://github.com/example/synthetic/pull/1","outcome":null});
        let mut bytes = format!("{valid}\n{{\"actor\":\"").into_bytes();
        bytes.push(0xc3); // first half of UTF-8 é, interrupted before completion
        std::fs::write(&path, &bytes).unwrap();
        let result = recover(&path).unwrap();
        assert_eq!(result.events, 1);
        assert!(result.projects["p"]
            .references
            .contains("https://github.com/example/synthetic/pull/1"));
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn ledger_alone_recovers_scoped_published_work_without_private_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        let event = |id: &str, reference: &str| LedgerEvent {
            auto_close: None,
            run_name: None,
            agent_kind: None,
            id: id.into(),
            at_ms: 1,
            kind: "artifact_reported".into(),
            actor: "agent".into(),
            project_id: Some("project".into()),
            project_name: Some("Synthetic release".into()),
            workstream_id: Some("work".into()),
            workstream_name: Some("Recovery".into()),
            run_id: Some("run".into()),
            artifact_id: None,
            reference: Some(reference.into()),
            outcome: None,
            push: None,
            status_parts: None,
        };
        crate::ledger::flush(
            &path,
            &[
                event("pr", "https://github.com/example/synthetic/pull/1"),
                event("doc", "https://example.org/published"),
                event(
                    "private",
                    "https://user:password@example.org/private?token=secret",
                ),
            ],
        )
        .unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        let recovered = recover(&path).unwrap();
        let p = &recovered.projects["project"];
        assert_eq!(p.references.len(), 2);
        assert!(p.names.contains("Synthetic release"));
        assert!(p.workstreams["work"].runs.contains("run"));
        assert!(!serde_json::to_string(&recovered)
            .unwrap()
            .contains("password"));
        assert!(!dir.path().join("state.json").exists());
    }
}
