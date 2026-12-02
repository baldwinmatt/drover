//! Private-text-free attributed outcomes, persisted independently in JSONL.
use crate::state::{now_ms, StateData};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LedgerEvent {
    #[serde(default)]
    pub push: Option<PushProvenance>,
    pub id: String,
    pub at_ms: u64,
    pub kind: String,
    pub actor: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub workstream_id: Option<String>,
    pub workstream_name: Option<String>,
    pub run_id: Option<String>,
    pub artifact_id: Option<String>,
    pub reference: Option<String>,
    pub outcome: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushProvenance {
    pub report_id: String,
    pub repository: String,
    pub reference: String,
    pub sha: Option<String>,
}
struct EventContext<'a> {
    ws: Option<&'a str>,
    project: Option<&'a str>,
    run: Option<&'a str>,
    artifact: Option<&'a str>,
}
fn event(
    data: &StateData,
    kind: &str,
    actor: &str,
    context: EventContext<'_>,
    outcome: Option<String>,
) -> LedgerEvent {
    let EventContext {
        ws,
        project,
        run,
        artifact,
    } = context;
    let outcome = outcome.or_else(|| {
        artifact
            .and_then(|id| data.artifact_data.artifacts.iter().find(|a| a.id == id))
            .filter(|a| {
                matches!(
                    a.identity,
                    crate::artifacts::ArtifactIdentity::UnresolvedFile { .. }
                )
            })
            .map(|_| "identity_unverified".into())
    });
    let w = ws.and_then(|id| data.workstreams.iter().find(|w| w.id == id));
    let p = project
        .or_else(|| w.map(|w| w.project_id.as_str()))
        .and_then(|id| data.projects.iter().find(|p| p.id == id));
    LedgerEvent {
        push: None,
        id: format!("event_{}", crate::random_hex(12)),
        at_ms: now_ms(),
        kind: kind.into(),
        actor: actor.into(),
        project_id: p.map(|p| p.id.clone()),
        project_name: p.map(|p| p.name.clone()),
        workstream_id: w.map(|w| w.id.clone()),
        workstream_name: w.map(|w| w.name.clone()),
        run_id: run.map(str::to_string),
        artifact_id: artifact.map(str::to_string),
        reference: artifact
            .and_then(|id| data.artifact_data.artifacts.iter().find(|a| a.id == id))
            .map(|a| a.identity.ledger_reference()),
        outcome,
    }
}
/// Compare durable domain values, never serialization of private run records.
pub fn changes(old: &StateData, new: &StateData) -> Vec<LedgerEvent> {
    let mut out = vec![];
    for p in &new.projects {
        match old.projects.iter().find(|o| o.id == p.id) {
            None => out.push(event(
                new,
                "project_created",
                "owner",
                EventContext {
                    ws: None,
                    project: Some(&p.id),
                    run: None,
                    artifact: None,
                },
                None,
            )),
            Some(o) if o.priority != p.priority => out.push(event(
                new,
                "priority_changed",
                "owner",
                EventContext {
                    ws: None,
                    project: Some(&p.id),
                    run: None,
                    artifact: None,
                },
                Some(format!("{:?}", p.priority).to_lowercase()),
            )),
            _ => {}
        }
    }
    for w in &new.workstreams {
        match old.workstreams.iter().find(|o| o.id == w.id) {
            None => out.push(event(
                new,
                "workstream_created",
                "owner",
                EventContext {
                    ws: Some(&w.id),
                    project: None,
                    run: None,
                    artifact: None,
                },
                None,
            )),
            Some(o) if o.priority != w.priority => out.push(event(
                new,
                "priority_changed",
                "owner",
                EventContext {
                    ws: Some(&w.id),
                    project: None,
                    run: None,
                    artifact: None,
                },
                Some(format!("{:?}", w.priority).to_lowercase()),
            )),
            _ => {}
        }
    }
    for r in &new.runs {
        let old = old.runs.iter().find(|o| o.id == r.id);
        if old.is_none() {
            out.push(event(
                new,
                if r.adopted {
                    "run_adopted"
                } else {
                    "run_launched"
                },
                "owner",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some(format!("{:?}", r.status).to_lowercase()),
            ));
        }
        if old.is_some_and(|o| o.status != r.status) {
            out.push(event(
                new,
                "run_outcome",
                "drover",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some(format!("{:?}", r.status).to_lowercase()),
            ));
        }
        if old.is_some_and(|o| o.workstream_id != r.workstream_id) {
            out.push(event(
                new,
                "run_moved",
                "owner",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                None,
            ));
        }
        if r.reported_status.is_some()
            && old.and_then(|o| o.reported_status.as_ref()) != r.reported_status.as_ref()
        {
            out.push(event(
                new,
                "status_reported",
                &format!("run:{}", r.id),
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                None,
            ));
        }
        if r.trust_decision.is_some()
            && old.and_then(|o| o.trust_decision.as_ref()) != r.trust_decision.as_ref()
        {
            out.push(event(
                new,
                "native_decision",
                "owner",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                r.trust_decision
                    .as_ref()
                    .map(|d| format!("{:?}", d.outcome).to_lowercase()),
            ));
        }
    }
    for q in &new.questions {
        let Some(r) = new.runs.iter().find(|r| r.id == q.run_id) else {
            continue;
        };
        let o = old.questions.iter().find(|o| o.id == q.id);
        if o.is_none() {
            out.push(event(
                new,
                "question_asked",
                &format!("run:{}", r.id),
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some(q.id.clone()),
            ));
        }
        if q.answer.is_some() && o.and_then(|o| o.answer.as_ref()).is_none() {
            out.push(event(
                new,
                "question_answered",
                "owner",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some(q.id.clone()),
            ));
        }
        if o.is_some_and(|o| o.status != q.status)
            && q.status == crate::state::QuestionStatus::Delivered
        {
            out.push(event(
                new,
                "answer_delivered",
                "drover",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some(q.id.clone()),
            ));
        }
    }
    for a in &new.artifact_data.attachments {
        if a.actor == "drover" {
            continue;
        }
        if old
            .artifact_data
            .attachments
            .iter()
            .find(|o| o.id == a.id)
            .is_some_and(|o| o.revision == a.revision)
        {
            continue;
        }
        if let Ok((p, w)) = a.scope.attribution(new) {
            out.push(event(
                new,
                if a.active {
                    "artifact_attached"
                } else {
                    "artifact_detached"
                },
                &a.actor,
                EventContext {
                    ws: w.as_deref(),
                    project: Some(&p),
                    run: None,
                    artifact: Some(&a.artifact_id),
                },
                None,
            ));
        }
    }
    for report in &new.artifact_data.reports {
        if old
            .artifact_data
            .reports
            .iter()
            .any(|o| o.id == report.id && o.run_id == report.run_id)
        {
            continue;
        }
        if let Some(r) = new.runs.iter().find(|r| r.id == report.run_id) {
            out.push(event(
                new,
                "artifact_reported",
                &format!("run:{}", r.id),
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: Some(&report.artifact_id),
                },
                None,
            ));
        }
    }
    for a in &new.artifact_data.attention {
        let old = old.artifact_data.attention.iter().find(|o| o.id == a.id);
        if old.is_none() {
            out.push(event(
                new,
                if a.kind == "handoff" {
                    "pr_handoff"
                } else {
                    "github_attention"
                },
                if a.kind == "handoff" {
                    "agent"
                } else {
                    "github"
                },
                EventContext {
                    ws: a.workstream_id.as_deref(),
                    project: Some(&a.project_id),
                    run: a.run_id.as_deref(),
                    artifact: Some(&a.artifact_id),
                },
                Some(a.kind.clone()),
            ));
        }
        if a.acknowledged_ms.is_some() && old.and_then(|o| o.acknowledged_ms).is_none() {
            out.push(event(
                new,
                "attention_acknowledged",
                "owner",
                EventContext {
                    ws: a.workstream_id.as_deref(),
                    project: Some(&a.project_id),
                    run: a.run_id.as_deref(),
                    artifact: Some(&a.artifact_id),
                },
                Some(a.kind.clone()),
            ));
        }
    }
    for report in &new.push_reports {
        let previous = old.push_reports.iter().find(|p| p.id == report.id);
        let provenance = PushProvenance {
            report_id: report.id.clone(),
            repository: report.repository.clone(),
            reference: report.reference.clone(),
            sha: report.sha.clone(),
        };
        if previous.is_none() {
            let mut entry = event(
                new,
                "push_reported",
                &format!("run:{}", report.run_id),
                EventContext {
                    ws: Some(&report.workstream_id),
                    project: Some(&report.project_id),
                    run: Some(&report.run_id),
                    artifact: None,
                },
                None,
            );
            entry.reference = Some(match &report.sha {
                Some(sha) => format!("https://github.com/{}/commit/{sha}", report.repository),
                None => format!("https://github.com/{}", report.repository),
            });
            entry.push = Some(provenance.clone());
            out.push(entry);
        }
        for artifact in &report.evidence_artifacts {
            if previous.is_some_and(|p| p.evidence_artifacts.contains(artifact)) {
                continue;
            }
            let mut entry=event(new,"push_evidence","github",EventContext {ws:Some(&report.workstream_id),project:Some(&report.project_id),run:Some(&report.run_id),artifact:Some(artifact)},Some("Observed matching commit; pusher attribution comes only from the explicit report".into()));
            entry.push = Some(provenance.clone());
            out.push(entry);
        }
    }
    for a in &new.artifact_data.artifacts {
        let identity_changed = old
            .artifact_data
            .artifacts
            .iter()
            .find(|o| o.id == a.id)
            .is_some_and(|old| old.identity != a.identity || old.aliases != a.aliases);
        if identity_changed {
            for attachment in new
                .artifact_data
                .attachments
                .iter()
                .filter(|attachment| attachment.artifact_id == a.id && attachment.active)
            {
                if let Ok((project, workstream)) = attachment.scope.attribution(new) {
                    out.push(event(
                        new,
                        "artifact_identity_reconciled",
                        "drover",
                        EventContext {
                            ws: workstream.as_deref(),
                            project: Some(&project),
                            run: None,
                            artifact: Some(&a.id),
                        },
                        None,
                    ));
                }
            }
        }
        if let Some(current) = &a.github {
            if old
                .artifact_data
                .artifacts
                .iter()
                .find(|o| o.id == a.id)
                .and_then(|o| o.github.as_ref())
                != Some(current)
            {
                let scopes: Vec<_> = new
                    .artifact_data
                    .attachments
                    .iter()
                    .filter(|x| x.artifact_id == a.id && x.active)
                    .collect();
                for scope in scopes {
                    if let Ok((p, w)) = scope.scope.attribution(new) {
                        out.push(event(
                            new,
                            "github_observed",
                            "github",
                            EventContext {
                                ws: w.as_deref(),
                                project: Some(&p),
                                run: None,
                                artifact: Some(&a.id),
                            },
                            Some(format!(
                                "{}; approvals={}",
                                current.state,
                                current.approved_reviews.len()
                            )),
                        ));
                    }
                }
            }
        }
    }
    out
}

pub fn read(path: &Path) -> Result<Vec<LedgerEvent>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let mut result = vec![];
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str(line) {
            Ok(event) => result.push(event),
            Err(_) if !text.ends_with('\n') && index + 1 == text.lines().count() => {}
            Err(e) => return Err(e).context("invalid ledger entry"),
        }
    }
    Ok(result)
}
fn repair_tail(path: &Path) -> Result<()> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if bytes.is_empty() || bytes.ends_with(b"\n") {
        return Ok(());
    }
    let begin = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let mut file = std::fs::OpenOptions::new().append(true).open(path)?;
    if serde_json::from_slice::<LedgerEvent>(&bytes[begin..]).is_ok() {
        file.write_all(b"\n")?;
    } else {
        file.set_len(begin as u64)?;
    }
    file.sync_all()?;
    Ok(())
}
/// The state outbox is committed before this best-effort append. Replay is ID-deduped.
pub fn flush(path: &Path, pending: &[LedgerEvent], deleted: &BTreeSet<String>) -> Result<()> {
    repair_tail(path)?;
    let existing = read(path)?;
    let mut ids: BTreeSet<_> = existing.iter().map(|e| e.id.clone()).collect();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    for event in pending {
        if deleted.contains(&event.id) || !ids.insert(event.id.clone()) {
            continue;
        }
        let mut line = serde_json::to_vec(event)?;
        line.push(b'\n');
        file.write_all(&line)?;
    }
    file.sync_all()?;
    Ok(())
}
pub fn delete(path: &Path, id: &str) -> Result<()> {
    let events = read(path)?;
    let tmp = path.with_extension("jsonl.tmp");
    let mut file = std::fs::File::create(&tmp)?;
    for event in events.iter().filter(|e| e.id != id) {
        serde_json::to_writer(&mut file, event)?;
        file.write_all(b"\n")?;
    }
    file.sync_all()?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::{ArtifactReference, AttachmentScope};
    use crate::state::Store;
    #[test]
    fn adoption_is_one_attributed_adoption_event_not_a_launch() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let pane = crate::herdr::Pane {
            pane_id: "w1:p1".into(),
            workspace_id: None,
            tab_id: None,
            terminal_id: Some("terminal".into()),
            focused: false,
            agent_status: Some("idle".into()),
            agent: Some("claude".into()),
            agent_session: Some("conversation".into()),
            cwd: Some("/tmp".into()),
        };
        let run = s.adopt_run(&w.id, "claude", "demo", &pane).unwrap();
        let events: Vec<_> = s
            .ledger_events()
            .unwrap()
            .into_iter()
            .filter(|e| e.run_id.as_ref() == Some(&run.id))
            .collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "run_adopted");
        assert_eq!(events[0].workstream_id.as_ref(), Some(&w.id));
    }
    #[test]
    fn outbox_survives_history_failure_replays_once_and_excludes_private_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let ledger = dir.path().join("ledger.jsonl");
        std::fs::create_dir(&ledger).unwrap();
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("Recovery project").unwrap();
        let w = s.create_workstream(&p.id, "Recovery workstream").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        s.report_status(&r.id, "PRIVATE_STATUS").unwrap();
        let q = s.ask_question(&r.id, "PRIVATE_QUESTION", &[]).unwrap();
        s.answer_question(&q.id, "PRIVATE_ANSWER").unwrap();
        let a = s
            .attach_artifact(
                AttachmentScope::Workstream(w.id.clone()),
                Some(ArtifactReference::Url {
                    url: "https://docs.example.test/read?token=PRIVATE_TOKEN#comments".into(),
                }),
                None,
                None,
                "Private document title",
            )
            .unwrap();
        assert!(!s.data.ledger_outbox.is_empty());
        drop(s);
        std::fs::remove_dir(&ledger).unwrap();
        let mut s = Store::open(&path).unwrap();
        let events = s.ledger_events().unwrap();
        assert!(events.iter().any(|e| e.artifact_id.as_ref() == Some(&a.id)
            && e.reference.as_deref() == Some("https://docs.example.test/read")));
        let ids: BTreeSet<_> = events.iter().map(|e| e.id.clone()).collect();
        assert_eq!(ids.len(), events.len());
        let text = std::fs::read_to_string(&ledger).unwrap();
        for private in [
            "PRIVATE_STATUS",
            "PRIVATE_QUESTION",
            "PRIVATE_ANSWER",
            "PRIVATE_TOKEN",
            "Private document title",
        ] {
            assert!(!text.contains(private), "leaked {private}");
        }
        s.create_project("After replay").unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        let events = s.ledger_events().unwrap();
        assert_eq!(
            events.iter().map(|e| &e.id).collect::<BTreeSet<_>>().len(),
            events.len()
        );
        std::fs::remove_file(&ledger).unwrap();
        let s = Store::open(&path).unwrap();
        assert_eq!(s.data.artifact_data.artifacts[0].id, a.id);
        assert_eq!(
            s.data.questions[0].answer.as_deref(),
            Some("PRIVATE_ANSWER")
        );
    }
    #[test]
    fn partial_append_recovers_from_state_outbox_and_owner_deletion_stays_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        s.create_project("P").unwrap();
        let event = s.ledger_events().unwrap()[0].clone();
        let ledger = s.ledger_path();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&ledger)
            .unwrap()
            .write_all(b"{\"id\":\"unfinished")
            .unwrap();
        flush(&ledger, std::slice::from_ref(&event), &BTreeSet::new()).unwrap();
        assert_eq!(read(&ledger).unwrap().len(), 1);
        s.delete_ledger_event(&event.id).unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert!(s.ledger_events().unwrap().iter().all(|e| e.id != event.id));
    }
}
