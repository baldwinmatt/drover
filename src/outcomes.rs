//! What agents did across runs, read from the ledger alone. The input is the
//! events the ledger reader already returns (tombstoned events removed), so this
//! module never opens a file and never sees question or answer text: the ledger
//! carries none, and only the fixed fields below are read from an event.
//!
//! Where the ledger cannot say something the answer is `"unknown"`, never a guess.
//! A run with no `agent_exited` or failed `run_outcome` event is not "unfinished":
//! it may simply still be running, so its `finished` is `unknown`.

use crate::history::HistoryStatus;
use crate::ledger::LedgerEvent;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DAY_MS: u64 = 86_400_000;
/// The window when `since` is not given.
pub const DEFAULT_WINDOW_MS: u64 = 7 * DAY_MS;
pub const BAD_SINCE: &str = "since must be a Unix timestamp in milliseconds";
const MAX_LABEL: usize = 120;
const MAX_ID: usize = 64;

/// `since` as a Unix timestamp in milliseconds; absent means the past seven days.
pub fn parse_since(raw: Option<&str>, now_ms: u64) -> Result<u64, &'static str> {
    match raw {
        None => Ok(now_ms.saturating_sub(DEFAULT_WINDOW_MS)),
        Some(text) => {
            let valid =
                !text.is_empty() && text.len() <= 16 && text.bytes().all(|b| b.is_ascii_digit());
            valid.then(|| text.parse().ok()).flatten().ok_or(BAD_SINCE)
        }
    }
}

/// A value the ledger either proves or cannot say; serialised as the value or `"unknown"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known<T>(pub Option<T>);
impl<T: Serialize> Serialize for Known<T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match &self.0 {
            Some(value) => value.serialize(s),
            None => s.serialize_str("unknown"),
        }
    }
}
impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for Known<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(d)?;
        if value == serde_json::Value::String("unknown".into()) {
            return Ok(Known(None));
        }
        serde_json::from_value(value)
            .map(|v| Known(Some(v)))
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Finished {
    /// The ledger recorded the agent exiting.
    Exited,
    /// The ledger recorded the run failing.
    Failed,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactRef {
    pub artifact_id: String,
    pub reference: Known<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushRef {
    pub reference: Known<String>,
    pub sha: Known<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunOutcome {
    pub run_id: String,
    pub link: String,
    pub run_name: Known<String>,
    pub launched_ms: Known<u64>,
    pub finished: Finished,
    pub finished_ms: Known<u64>,
    pub duration_ms: Known<u64>,
    /// Questions the agent asked inside the window.
    pub owner_needed: usize,
    pub artifacts: Vec<ArtifactRef>,
    pub pushes: Vec<PushRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkstreamOutcomes {
    pub project_id: String,
    pub project_name: Known<String>,
    pub workstream_id: String,
    pub workstream_name: Known<String>,
    pub link: String,
    pub runs: Vec<RunOutcome>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Outcomes {
    /// The history reader's marker: `ready`, `missing` (no ledger) or `incomplete`
    /// (some records could not be read; the rest is shown).
    pub status: HistoryStatus,
    pub message: Option<String>,
    pub since_ms: u64,
    pub until_ms: u64,
    pub workstreams: Vec<WorkstreamOutcomes>,
}

fn id_valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
}

fn label(text: &Option<String>) -> Known<String> {
    let clean: String = text
        .as_deref()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_LABEL)
        .collect();
    Known((!clean.trim().is_empty()).then(|| clean.trim().to_string()))
}

#[derive(Default)]
struct RunFacts {
    project_id: String,
    project_name: Option<String>,
    workstream_id: String,
    workstream_name: Option<String>,
    name: Option<String>,
    launched_ms: Option<u64>,
    finish: Option<(Finished, u64)>,
    in_window: bool,
    first_ms: u64,
    questions: usize,
    artifacts: BTreeMap<String, Option<String>>,
    pushes: Vec<PushRef>,
}

/// Summarise `events` (already stripped of tombstoned entries) for the window
/// starting at `since_ms`. `skipped_records` is the reader's count of ledger
/// lines it could not read; `ledger_exists` is false when there is no ledger file.
pub fn summarize(
    events: &[LedgerEvent],
    skipped_records: usize,
    ledger_exists: bool,
    since_ms: u64,
    until_ms: u64,
) -> Outcomes {
    let mut incomplete = skipped_records > 0;
    let mut runs: BTreeMap<String, RunFacts> = BTreeMap::new();
    let mut ordered: Vec<&LedgerEvent> = events.iter().collect();
    ordered.sort_by_key(|e| e.at_ms);
    for event in ordered {
        let (Some(run_id), Some(project_id), Some(workstream_id)) = (
            event.run_id.as_deref(),
            event.project_id.as_deref(),
            event.workstream_id.as_deref(),
        ) else {
            continue;
        };
        if ![run_id, project_id, workstream_id]
            .into_iter()
            .all(id_valid)
        {
            incomplete = true;
            continue;
        }
        let facts = runs.entry(run_id.to_string()).or_insert_with(|| RunFacts {
            project_id: project_id.into(),
            workstream_id: workstream_id.into(),
            first_ms: event.at_ms,
            ..RunFacts::default()
        });
        facts.project_name = event.project_name.clone().or(facts.project_name.take());
        facts.workstream_name = event
            .workstream_name
            .clone()
            .or(facts.workstream_name.take());
        if event
            .run_name
            .as_deref()
            .is_some_and(|n| !n.trim().is_empty())
        {
            facts.name = event.run_name.clone();
        }
        let in_window = event.at_ms >= since_ms && event.at_ms <= until_ms;
        match event.kind.as_str() {
            "run_launched" | "run_adopted" if facts.launched_ms.is_none() => {
                facts.launched_ms = Some(event.at_ms);
            }
            "agent_exited" => facts.finish = Some((Finished::Exited, event.at_ms)),
            "run_outcome" => match event.outcome.as_deref() {
                Some("failed") => facts.finish = Some((Finished::Failed, event.at_ms)),
                Some("running") | Some("launching") => facts.finish = None,
                _ => {}
            },
            _ => {}
        }
        if !in_window {
            continue;
        }
        facts.in_window = true;
        match event.kind.as_str() {
            "question_asked" => facts.questions += 1,
            "artifact_reported" => {
                if let Some(id) = event.artifact_id.as_deref().filter(|id| id_valid(id)) {
                    facts
                        .artifacts
                        .entry(id.to_string())
                        .or_insert_with(|| event.reference.clone());
                }
            }
            "push_reported" => facts.pushes.push(PushRef {
                reference: Known(event.reference.clone()),
                sha: Known(event.push.as_ref().and_then(|p| p.sha.clone())),
            }),
            _ => {}
        }
    }
    let mut by_workstream: BTreeMap<(String, String), WorkstreamOutcomes> = BTreeMap::new();
    let mut included: Vec<(&String, &RunFacts)> =
        runs.iter().filter(|(_, f)| f.in_window).collect();
    included.sort_by_key(|(id, f)| (f.launched_ms.unwrap_or(f.first_ms), (*id).clone()));
    for (run_id, facts) in included {
        let workstream = by_workstream
            .entry((facts.project_id.clone(), facts.workstream_id.clone()))
            .or_insert_with(|| WorkstreamOutcomes {
                project_id: facts.project_id.clone(),
                project_name: label(&facts.project_name),
                workstream_id: facts.workstream_id.clone(),
                workstream_name: label(&facts.workstream_name),
                link: format!("#ws:{}", facts.workstream_id),
                runs: Vec::new(),
            });
        let (finished, finished_ms) = match facts.finish {
            Some((finished, at)) => (finished, Some(at)),
            None => (Finished::Unknown, None),
        };
        let duration = match (finished, facts.launched_ms, finished_ms) {
            (Finished::Exited, Some(start), Some(end)) if end >= start => Some(end - start),
            _ => None,
        };
        workstream.runs.push(RunOutcome {
            run_id: run_id.clone(),
            link: format!("#run:{run_id}"),
            run_name: label(&facts.name),
            launched_ms: Known(facts.launched_ms),
            finished,
            finished_ms: Known(finished_ms),
            duration_ms: Known(duration),
            owner_needed: facts.questions,
            artifacts: facts
                .artifacts
                .iter()
                .map(|(id, reference)| ArtifactRef {
                    artifact_id: id.clone(),
                    reference: Known(reference.clone()),
                })
                .collect(),
            pushes: facts.pushes.clone(),
        });
    }
    let (status, message) = if !ledger_exists {
        (
            HistoryStatus::Missing,
            Some("Outcomes are unavailable because the ledger is missing.".to_string()),
        )
    } else if incomplete {
        (
            HistoryStatus::Incomplete,
            Some(
                "Some ledger entries could not be read. Showing the readable entries.".to_string(),
            ),
        )
    } else {
        (HistoryStatus::Ready, None)
    };
    Outcomes {
        status,
        message,
        since_ms,
        until_ms,
        workstreams: by_workstream.into_values().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_000_000_000_000;

    fn ev(id: &str, at: u64, kind: &str, run: &str, outcome: Option<&str>) -> LedgerEvent {
        serde_json::from_value(serde_json::json!({
            "id": id, "at_ms": at, "kind": kind, "actor": "drover",
            "project_id": "proj_1", "project_name": "Proj",
            "workstream_id": "ws_1", "workstream_name": "Work",
            "run_id": run, "artifact_id": null, "reference": null,
            "outcome": outcome,
        }))
        .unwrap()
    }

    #[test]
    fn since_accepts_milliseconds_and_defaults_to_a_week() {
        assert_eq!(parse_since(Some("12345"), 9), Ok(12345));
        assert_eq!(parse_since(None, 10 * DAY_MS), Ok(3 * DAY_MS));
        assert_eq!(parse_since(None, 5), Ok(0));
        for bad in [
            "",
            "abc",
            "-1",
            "1.5",
            "1e3",
            " 7",
            "99999999999999999999",
            "7d",
        ] {
            assert_eq!(parse_since(Some(bad), 0), Err(BAD_SINCE), "{bad:?}");
        }
    }

    #[test]
    fn a_week_window_counts_only_the_window_and_keeps_what_it_cannot_prove_unknown() {
        let week = 7 * DAY_MS;
        let now = T0 + 10 * DAY_MS;
        let since = now - week;
        let mut events = vec![
            // Finished inside the window; launched before it: duration still proven.
            ev("e1", T0, "run_launched", "run_a", Some("running")),
            ev("e2", since + 1000, "question_asked", "run_a", Some("q1")),
            ev("e3", since + 2000, "question_asked", "run_a", Some("q2")),
            ev("e4", since + 5000, "agent_exited", "run_a", None),
            // Entirely before the window: not listed.
            ev("e5", T0 + 1, "run_launched", "run_old", Some("running")),
            ev("e6", T0 + 2, "agent_exited", "run_old", None),
            // In the window with no exit recorded: finished is unknown, not "no".
            ev("e7", since + 10, "run_launched", "run_b", Some("running")),
            // Failed launch.
            ev("e8", since + 20, "run_launched", "run_c", Some("launching")),
            ev("e9", since + 30, "run_outcome", "run_c", Some("failed")),
        ];
        let mut artifact = ev("e10", since + 3000, "artifact_reported", "run_a", None);
        artifact.artifact_id = Some("artifact_1".into());
        events.push(artifact);
        let mut push = ev("e11", since + 4000, "push_reported", "run_a", None);
        push.reference = Some("https://github.com/o/r/commit/abc".into());
        events.push(push);
        let out = summarize(&events, 0, true, since, now);
        assert_eq!(out.status, HistoryStatus::Ready);
        assert_eq!(out.workstreams.len(), 1);
        let runs = &out.workstreams[0].runs;
        let ids: Vec<_> = runs.iter().map(|r| r.run_id.as_str()).collect();
        assert_eq!(
            ids,
            ["run_a", "run_b", "run_c"],
            "the old run is outside the window"
        );
        let a = &runs[0];
        assert_eq!(a.finished, Finished::Exited);
        assert_eq!(a.duration_ms, Known(Some(since + 5000 - T0)));
        assert_eq!(a.owner_needed, 2);
        assert_eq!(a.artifacts[0].artifact_id, "artifact_1");
        assert_eq!(a.artifacts[0].reference, Known(None));
        assert_eq!(a.pushes.len(), 1);
        assert_eq!(a.link, "#run:run_a");
        let b = &runs[1];
        assert_eq!(b.finished, Finished::Unknown);
        assert_eq!(b.duration_ms, Known(None));
        assert_eq!(runs[2].finished, Finished::Failed);
        assert_eq!(runs[2].duration_ms, Known(None));
        let json = serde_json::to_value(&out).unwrap();
        assert_eq!(json["workstreams"][0]["runs"][1]["finished"], "unknown");
        assert_eq!(json["workstreams"][0]["runs"][1]["duration_ms"], "unknown");
        assert_eq!(
            json["workstreams"][0]["runs"][0]["duration_ms"],
            since + 5000 - T0
        );
        let back: Outcomes = serde_json::from_value(json).unwrap();
        assert_eq!(back, out);
    }

    #[test]
    fn a_missing_ledger_is_an_explicit_marker_and_a_partial_one_says_incomplete() {
        let missing = summarize(&[], 0, false, 0, 10);
        assert_eq!(missing.status, HistoryStatus::Missing);
        assert!(missing.message.is_some() && missing.workstreams.is_empty());
        let events = [ev("e1", 5, "run_launched", "run_a", Some("running"))];
        let partial = summarize(&events, 2, true, 0, 10);
        assert_eq!(partial.status, HistoryStatus::Incomplete);
        assert_eq!(
            partial.workstreams[0].runs.len(),
            1,
            "the readable part is shown"
        );
    }

    #[test]
    fn nothing_but_the_fixed_fields_reaches_the_response() {
        let mut hostile = ev("e1", 5, "question_asked", "run_a", Some("q1"));
        hostile.run_name = Some("name\u{7}with\u{1b}[31m control".into());
        let line = serde_json::json!({
            "id": "e2", "at_ms": 6, "kind": "question_answered", "actor": "owner",
            "project_id": "proj_1", "workstream_id": "ws_1", "run_id": "run_a",
            "artifact_id": null, "reference": null, "outcome": null,
            "question": "SECRET-QUESTION", "answer": "SECRET-ANSWER", "text": "SECRET-TEXT",
        });
        let events = [hostile, serde_json::from_value(line).unwrap()];
        let text = serde_json::to_string(&summarize(&events, 0, true, 0, 10)).unwrap();
        assert!(!text.contains("SECRET"), "{text}");
        assert!(
            !text.contains('\u{7}') && !text.contains("\\u001b"),
            "{text}"
        );
    }

    #[test]
    fn a_tombstoned_entry_is_not_counted_and_a_real_ledger_reads_through_the_store() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
        let path = store.ledger_path();
        assert!(!path.exists(), "no ledger yet");
        let missing = store.ledger_read().unwrap();
        let out = summarize(
            &missing.events,
            missing.skipped_records,
            path.exists(),
            0,
            u64::MAX,
        );
        assert_eq!(out.status, HistoryStatus::Missing);
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        for (id, kind) in [("q1", "question_asked"), ("q2", "question_asked")] {
            let mut event = ev(id, 100, kind, "run_a", Some("x"));
            event.project_id = Some(project.id.clone());
            event.workstream_id = Some(ws.id.clone());
            writeln!(file, "{}", serde_json::to_string(&event).unwrap()).unwrap();
        }
        store.delete_ledger_event("q2").unwrap();
        let read = store.ledger_read().unwrap();
        let out = summarize(&read.events, read.skipped_records, true, 0, u64::MAX);
        assert_eq!(out.status, HistoryStatus::Ready);
        let run = &out.workstreams[0].runs[0];
        assert_eq!(
            run.owner_needed, 1,
            "the tombstoned question is not counted"
        );
    }
}
