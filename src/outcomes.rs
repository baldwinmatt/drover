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
/// The most runs listed for one workstream (the newest are kept).
pub const MAX_RUNS_PER_WORKSTREAM: usize = 200;
/// The most artifacts, and the most pushes, listed for one run.
pub const MAX_ITEMS_PER_RUN: usize = 50;
/// The event kinds the summary reads. Only these need a project and a workstream
/// to be placed; any other event that carries a run id is not used.
const LIFECYCLE_KINDS: [&str; 8] = [
    "run_launched",
    "run_adopted",
    "run_outcome",
    "agent_exited",
    "question_asked",
    "artifact_reported",
    "push_reported",
    "run_moved",
];
const MAX_REFERENCE: usize = 512;
const MAX_SHA: usize = 64;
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
    /// Artifacts and pushes beyond [`MAX_ITEMS_PER_RUN`] that are not listed.
    pub artifacts_cut: usize,
    pub pushes: Vec<PushRef>,
    pub pushes_cut: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkstreamOutcomes {
    pub project_id: String,
    pub project_name: Known<String>,
    pub workstream_id: String,
    pub workstream_name: Known<String>,
    pub link: String,
    pub runs: Vec<RunOutcome>,
    /// Older runs beyond [`MAX_RUNS_PER_WORKSTREAM`] that are not listed.
    pub runs_cut: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Outcomes {
    /// The history reader's marker: `ready`, `missing` (no ledger) or `incomplete`
    /// (some records could not be read; the rest is shown).
    pub status: HistoryStatus,
    pub message: Option<String>,
    pub since_ms: u64,
    pub until_ms: u64,
    /// True when any run, artifact or push was left out to bound the response.
    pub truncated: bool,
    pub workstreams: Vec<WorkstreamOutcomes>,
}

fn id_valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
}

/// A reference the response may carry: an `http(s)` URL of at most 512 bytes with
/// no whitespace or control character. Anything else (a `javascript:` URL, a
/// newline, 10 KB of text) is `unknown`, never truncated or cleaned into a
/// different value.
fn safe_reference(raw: Option<&str>) -> Known<String> {
    Known(
        raw.filter(|r| {
            r.len() <= MAX_REFERENCE
                && (r.starts_with("https://") || r.starts_with("http://"))
                && r.len() > "https://".len()
                && !r.chars().any(|c| c.is_control() || c.is_whitespace())
        })
        .map(str::to_string),
    )
}

/// A commit id: 7 to 64 hexadecimal characters, else `unknown`.
fn safe_sha(raw: Option<&str>) -> Known<String> {
    Known(
        raw.filter(|s| {
            (7..=MAX_SHA).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .map(str::to_string),
    )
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
    let empty = |status, message: &str, shown_since| Outcomes {
        status,
        message: Some(message.to_string()),
        since_ms: shown_since,
        until_ms,
        truncated: false,
        workstreams: Vec::new(),
    };
    if !ledger_exists {
        return empty(
            HistoryStatus::Missing,
            "Outcomes are unavailable because the ledger is missing.",
            since_ms.min(until_ms),
        );
    }
    if since_ms > until_ms {
        return empty(
            HistoryStatus::Ready,
            "since is in the future, so no run is listed.",
            until_ms,
        );
    }
    let (workstreams, truncated, unplaced) = collect(events, since_ms, until_ms);
    let incomplete = skipped_records > 0 || unplaced;
    Outcomes {
        status: if incomplete {
            HistoryStatus::Incomplete
        } else {
            HistoryStatus::Ready
        },
        message: incomplete.then(|| {
            let mut parts = Vec::new();
            if skipped_records > 0 {
                parts.push("Some ledger entries could not be read.");
            }
            if unplaced {
                parts.push(
                    "Some run events carry no project or workstream, so those runs are not listed.",
                );
            }
            format!("{} Showing the readable entries.", parts.join(" "))
        }),
        since_ms,
        until_ms,
        truncated,
        workstreams,
    }
}

/// The runs with an event in `[since_ms, until_ms]`, grouped by workstream and
/// bounded; whether anything was cut; whether an event was unusable.
fn collect(
    events: &[LedgerEvent],
    since_ms: u64,
    until_ms: u64,
) -> (Vec<WorkstreamOutcomes>, bool, bool) {
    let mut unplaced = false;
    let mut runs: BTreeMap<String, RunFacts> = BTreeMap::new();
    let mut ordered: Vec<&LedgerEvent> = events.iter().filter(|e| e.at_ms <= until_ms).collect();
    ordered.sort_by_key(|e| e.at_ms);
    for event in ordered {
        let Some(run_id) = event.run_id.as_deref() else {
            continue;
        };
        // Only an event the summary needs, inside the window, can make the
        // result incomplete; every other event with a run id is just not used.
        let needed = event.at_ms >= since_ms && LIFECYCLE_KINDS.contains(&event.kind.as_str());
        let (Some(project_id), Some(workstream_id)) =
            (event.project_id.as_deref(), event.workstream_id.as_deref())
        else {
            unplaced |= needed;
            continue;
        };
        if ![run_id, project_id, workstream_id]
            .into_iter()
            .all(id_valid)
        {
            unplaced |= needed;
            continue;
        }
        let facts = runs.entry(run_id.to_string()).or_insert_with(|| RunFacts {
            project_id: project_id.into(),
            workstream_id: workstream_id.into(),
            first_ms: event.at_ms,
            ..RunFacts::default()
        });
        if event.kind == "run_moved" {
            // The latest placement in the ledger wins. A stored name belongs to
            // its id: it is kept only for a move within the same project or
            // workstream and only when the move carries no non-empty name of
            // its own; a different id takes the event's name, `unknown` if none.
            let usable = |name: &Option<String>| {
                name.as_deref()
                    .is_some_and(|n| !n.trim().is_empty())
                    .then(|| name.clone())
                    .flatten()
            };
            facts.project_name = usable(&event.project_name).or_else(|| {
                (facts.project_id == project_id)
                    .then(|| facts.project_name.take())
                    .flatten()
            });
            facts.workstream_name = usable(&event.workstream_name).or_else(|| {
                (facts.workstream_id == workstream_id)
                    .then(|| facts.workstream_name.take())
                    .flatten()
            });
            facts.project_id = project_id.into();
            facts.workstream_id = workstream_id.into();
        } else {
            facts.project_name = facts.project_name.take().or(event.project_name.clone());
            facts.workstream_name = facts
                .workstream_name
                .take()
                .or(event.workstream_name.clone());
        }
        if event
            .run_name
            .as_deref()
            .is_some_and(|n| !n.trim().is_empty())
        {
            facts.name = event.run_name.clone();
        }
        match event.kind.as_str() {
            "run_launched" | "run_adopted" if facts.launched_ms.is_none() => {
                facts.launched_ms = Some(event.at_ms);
            }
            // A failure is not undone by a later exit.
            "agent_exited" if !matches!(facts.finish, Some((Finished::Failed, _))) => {
                facts.finish = Some((Finished::Exited, event.at_ms));
            }
            "run_outcome" => match event.outcome.as_deref() {
                Some("failed") => facts.finish = Some((Finished::Failed, event.at_ms)),
                Some("running") | Some("launching") => facts.finish = None,
                _ => {}
            },
            _ => {}
        }
        if event.at_ms < since_ms {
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
            "push_reported" => {
                let push = PushRef {
                    reference: safe_reference(event.reference.as_deref()),
                    sha: safe_sha(event.push.as_ref().and_then(|p| p.sha.as_deref())),
                };
                // The same push reported twice counts once.
                let same = |other: &PushRef| match (&push.reference.0, &push.sha.0) {
                    (Some(reference), _) => other.reference.0.as_ref() == Some(reference),
                    (None, Some(sha)) => {
                        other.reference.0.is_none() && other.sha.0.as_ref() == Some(sha)
                    }
                    (None, None) => false,
                };
                if !facts.pushes.iter().any(same) {
                    facts.pushes.push(push);
                }
            }
            _ => {}
        }
    }
    let mut by_workstream: BTreeMap<(String, String), Vec<(&String, &RunFacts)>> = BTreeMap::new();
    for (run_id, facts) in runs.iter().filter(|(_, f)| f.in_window) {
        by_workstream
            .entry((facts.project_id.clone(), facts.workstream_id.clone()))
            .or_default()
            .push((run_id, facts));
    }
    let mut truncated = false;
    let mut out = Vec::new();
    for ((project_id, workstream_id), mut members) in by_workstream {
        members.sort_by_key(|(id, f)| (f.launched_ms.unwrap_or(f.first_ms), (*id).clone()));
        let runs_cut = members.len().saturating_sub(MAX_RUNS_PER_WORKSTREAM);
        truncated |= runs_cut > 0;
        let members = members.split_off(runs_cut);
        let newest = members.last().map(|(_, f)| *f);
        let mut workstream = WorkstreamOutcomes {
            project_id,
            project_name: label(&newest.and_then(|f| f.project_name.clone())),
            workstream_id: workstream_id.clone(),
            workstream_name: label(&newest.and_then(|f| f.workstream_name.clone())),
            link: format!("#ws:{workstream_id}"),
            runs: Vec::new(),
            runs_cut,
        };
        for (run_id, facts) in members {
            let (finished, finished_ms) = match facts.finish {
                Some((finished, at)) => (finished, Some(at)),
                None => (Finished::Unknown, None),
            };
            let duration = match (finished, facts.launched_ms, finished_ms) {
                (Finished::Exited, Some(start), Some(end)) if end >= start => Some(end - start),
                _ => None,
            };
            let artifacts_cut = facts.artifacts.len().saturating_sub(MAX_ITEMS_PER_RUN);
            let pushes_cut = facts.pushes.len().saturating_sub(MAX_ITEMS_PER_RUN);
            truncated |= artifacts_cut > 0 || pushes_cut > 0;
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
                    .take(MAX_ITEMS_PER_RUN)
                    .map(|(id, reference)| ArtifactRef {
                        artifact_id: id.clone(),
                        reference: safe_reference(reference.as_deref()),
                    })
                    .collect(),
                artifacts_cut,
                pushes: facts
                    .pushes
                    .iter()
                    .take(MAX_ITEMS_PER_RUN)
                    .cloned()
                    .collect(),
                pushes_cut,
            });
        }
        out.push(workstream);
    }
    (out, truncated, unplaced)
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

    #[test]
    fn hostile_references_and_shas_never_reach_the_response() {
        let huge = format!("https://example.com/{}", "a".repeat(10_000));
        let hostile = [
            "javascript:alert(1)",
            "data:text/html,<script>1</script>",
            "https://example.com/a\nInjected: header",
            "https://example.com/\u{1b}[31mred",
            "https://exa mple.com/",
            "ftp://example.com/x",
            huge.as_str(),
        ];
        let mut events = Vec::new();
        for (n, reference) in hostile.iter().enumerate() {
            let mut artifact = ev(&format!("a{n}"), 10, "artifact_reported", "run_a", None);
            artifact.artifact_id = Some(format!("artifact_{n}"));
            artifact.reference = Some((*reference).into());
            events.push(artifact);
            let mut push = ev(&format!("p{n}"), 11, "push_reported", "run_a", None);
            push.reference = Some((*reference).into());
            push.push = Some(crate::ledger::PushProvenance {
                report_id: "r".into(),
                repository: "o/r".into(),
                reference: "x".into(),
                sha: Some(format!("zz{n}\n; rm -rf /")),
            });
            events.push(push);
        }
        let mut good = ev("pg", 12, "push_reported", "run_a", None);
        good.reference = Some("https://github.com/o/r/commit/abc123".into());
        good.push = Some(crate::ledger::PushProvenance {
            report_id: "r".into(),
            repository: "o/r".into(),
            reference: "x".into(),
            sha: Some("abc123def".into()),
        });
        events.push(good);
        let text = serde_json::to_string(&summarize(&events, 0, true, 0, 100)).unwrap();
        for bad in [
            "javascript",
            "data:text",
            "Injected",
            "\\u001b",
            "exa mple",
            "ftp:",
            "rm -rf",
            "zz",
        ] {
            assert!(!text.contains(bad), "{bad} reached the response: {text}");
        }
        assert!(
            text.len() < 8_000,
            "a 10 KB value was passed through: {}",
            text.len()
        );
        assert!(text.contains("https://github.com/o/r/commit/abc123"));
        assert!(text.contains("abc123def"));
    }

    fn only_run(out: &Outcomes) -> &RunOutcome {
        &out.workstreams[0].runs[0]
    }

    #[test]
    fn the_latest_run_moved_wins_and_the_run_is_listed_under_its_new_workstream() {
        let mut moved = ev("m1", 50, "run_moved", "run_a", None);
        moved.workstream_id = Some("ws_2".into());
        moved.workstream_name = Some("Elsewhere".into());
        let events = [
            ev("e1", 10, "run_launched", "run_a", Some("running")),
            moved,
        ];
        let out = summarize(&events, 0, true, 0, 100);
        assert_eq!(out.workstreams.len(), 1, "{out:?}");
        assert_eq!(out.workstreams[0].workstream_id, "ws_2");
        assert_eq!(
            out.workstreams[0].workstream_name,
            Known(Some("Elsewhere".into()))
        );
        assert_eq!(only_run(&out).launched_ms, Known(Some(10)));
    }

    #[test]
    fn a_later_exit_never_overwrites_a_failure_and_events_after_until_set_nothing() {
        let events = [
            ev("e1", 10, "run_launched", "run_a", Some("launching")),
            ev("e2", 20, "run_outcome", "run_a", Some("failed")),
            ev("e3", 30, "agent_exited", "run_a", None),
            ev("e4", 10, "run_launched", "run_b", Some("running")),
            ev("e5", 500, "agent_exited", "run_b", None),
        ];
        let out = summarize(&events, 0, true, 0, 100);
        let runs = &out.workstreams[0].runs;
        assert_eq!(
            runs[0].finished,
            Finished::Failed,
            "failed wins over a later exit"
        );
        assert_eq!(runs[0].finished_ms, Known(Some(20)));
        assert_eq!(
            runs[1].finished,
            Finished::Unknown,
            "an event after until sets nothing"
        );
        assert_eq!(runs[1].duration_ms, Known(None));
    }

    #[test]
    fn a_future_since_is_an_empty_ready_window_clamped_to_until() {
        let events = [ev("e1", 10, "run_launched", "run_a", Some("running"))];
        let out = summarize(&events, 0, true, 5_000, 100);
        assert_eq!(out.status, HistoryStatus::Ready);
        assert!(out.workstreams.is_empty());
        assert_eq!((out.since_ms, out.until_ms), (100, 100));
        assert!(out.message.as_deref().unwrap().contains("future"));
    }

    #[test]
    fn a_run_event_without_a_project_or_workstream_marks_the_result_incomplete() {
        let mut headless = ev("e1", 10, "question_asked", "run_x", Some("q"));
        headless.workstream_id = None;
        let events = [
            ev("e0", 5, "run_launched", "run_a", Some("running")),
            headless,
        ];
        let out = summarize(&events, 0, true, 0, 100);
        assert_eq!(out.status, HistoryStatus::Incomplete);
        assert!(out.message.is_some());
        assert_eq!(
            out.workstreams[0].runs.len(),
            1,
            "the readable run is still shown"
        );
    }

    #[test]
    fn the_response_is_bounded_with_a_marker_and_counts_of_what_was_cut() {
        let mut events = Vec::new();
        for n in 0..(MAX_RUNS_PER_WORKSTREAM + 5) {
            events.push(ev(
                &format!("l{n}"),
                10 + n as u64,
                "run_launched",
                &format!("run_{n:04}"),
                Some("running"),
            ));
        }
        for n in 0..(MAX_ITEMS_PER_RUN + 7) {
            let mut artifact = ev(
                &format!("a{n}"),
                1000 + n as u64,
                "artifact_reported",
                "run_0204",
                None,
            );
            artifact.artifact_id = Some(format!("artifact_{n}"));
            events.push(artifact);
            let mut push = ev(
                &format!("p{n}"),
                1000 + n as u64,
                "push_reported",
                "run_0204",
                None,
            );
            push.reference = Some(format!("https://github.com/o/r/commit/{n:07x}"));
            events.push(push);
        }
        // The same push reported twice counts once.
        let mut again = ev("pdup", 2000, "push_reported", "run_0204", None);
        again.reference = Some("https://github.com/o/r/commit/0000000".into());
        events.push(again);
        let out = summarize(&events, 0, true, 0, 10_000);
        assert!(out.truncated);
        let workstream = &out.workstreams[0];
        assert_eq!(workstream.runs.len(), MAX_RUNS_PER_WORKSTREAM);
        assert_eq!(workstream.runs_cut, 5);
        // The newest runs are kept: the busiest run is the last one launched.
        let busy = workstream
            .runs
            .iter()
            .find(|r| r.run_id == "run_0204")
            .unwrap();
        assert_eq!(busy.artifacts.len(), MAX_ITEMS_PER_RUN);
        assert_eq!(busy.artifacts_cut, 7);
        assert_eq!(busy.pushes.len(), MAX_ITEMS_PER_RUN);
        assert_eq!(busy.pushes_cut, 7, "duplicates are merged before counting");
        let small = summarize(&events[..3], 0, true, 0, 10_000);
        assert!(!small.truncated);
    }

    /// A ledger written by a real store through the run lifecycle, ending with
    /// the deletion of the whole workstream and project: events written about a
    /// record that no longer exists carry a run id and no workstream.
    #[test]
    fn a_real_stores_ledger_through_a_full_lifecycle_and_deletion_stays_ready() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let kept = store.create_run(&ws.id, "claude", "/tmp", "none").unwrap();
        let failed = store.create_run(&ws.id, "claude", "/tmp", "none").unwrap();
        store
            .name_run(&kept.id, crate::state::AgentKind::Review, Some("named"))
            .unwrap();
        store.report_status(&kept.id, "working").unwrap();
        let question = store
            .ask_question(&kept.id, "a private question", &[])
            .unwrap();
        store
            .answer_question(&question.id, "a private answer")
            .unwrap();
        store
            .update_run(&kept.id, |r| r.exited_ms = Some(crate::state::now_ms()))
            .unwrap();
        store
            .update_run(&failed.id, |r| r.status = crate::state::RunStatus::Failed)
            .unwrap();
        store
            .update_run(&kept.id, |r| r.archived_ms = Some(crate::state::now_ms()))
            .unwrap();
        store
            .update_run(&kept.id, |r| r.archived_ms = None)
            .unwrap();
        let read = store.ledger_read().unwrap();
        let before = summarize(&read.events, read.skipped_records, true, 0, u64::MAX);
        assert_eq!(before.status, HistoryStatus::Ready, "{before:?}");
        assert_eq!(before.workstreams[0].runs.len(), 2);
        for id in [&kept.id, &failed.id] {
            store
                .update_run(id, |r| {
                    r.exited_ms.get_or_insert(crate::state::now_ms());
                    r.archived_ms = Some(crate::state::now_ms());
                })
                .unwrap();
        }
        store.data.questions[0].status = crate::state::QuestionStatus::Delivered;
        let archive = Some(crate::lifecycle::Archive {
            at_ms: 1,
            action_id: "a".into(),
            cascade: None,
        });
        store.data.projects[0].archive = archive.clone();
        store.data.workstreams[0].archive = archive;
        // Delete the project with its workstream and runs.
        let target = crate::deletion::Target::Project(project.id.clone());
        let preview = store
            .data
            .deletion_preview(&target)
            .unwrap_or_else(|e| panic!("{e:#} {:?}", store.data.deletion_blockers(&target)));
        let runs = store.data.deletion_runs(&target).unwrap();
        store
            .delete_records(&preview, &preview.confirmation, &runs)
            .unwrap();
        let read = store.ledger_read().unwrap();
        let kinds: std::collections::BTreeSet<&str> =
            read.events.iter().map(|e| e.kind.as_str()).collect();
        let headless: Vec<&str> = read
            .events
            .iter()
            .filter(|e| e.run_id.is_some() && (e.workstream_id.is_none() || e.project_id.is_none()))
            .map(|e| e.kind.as_str())
            .collect();
        eprintln!("kinds {kinds:?}\nrun events without a workstream: {headless:?}");
        let after = summarize(&read.events, read.skipped_records, true, 0, u64::MAX);
        assert_eq!(after.status, HistoryStatus::Ready, "{headless:?} {after:?}");
    }

    #[test]
    fn only_the_events_the_summary_needs_inside_the_window_can_make_it_incomplete() {
        let headless = |id: &str, at: u64, kind: &str| {
            let mut e = ev(id, at, kind, "run_x", Some("x"));
            e.workstream_id = None;
            e.project_id = None;
            e
        };
        let base = ev("e0", 50, "run_launched", "run_a", Some("running"));
        // Kinds the summary does not read, and needed kinds before the window.
        let quiet = [
            base.clone(),
            headless("h1", 60, "owner_prompt"),
            headless("h2", 61, "run_deleted"),
            headless("h3", 62, "native_decision"),
            headless("h4", 5, "question_asked"),
        ];
        let out = summarize(&quiet, 0, true, 10, 100);
        assert_eq!(out.status, HistoryStatus::Ready, "{out:?}");
        assert!(out.message.is_none());
        // A needed kind inside the window, said truthfully.
        let loud = [base, headless("h5", 70, "question_asked")];
        let out = summarize(&loud, 0, true, 10, 100);
        assert_eq!(out.status, HistoryStatus::Incomplete);
        let message = out.message.unwrap();
        assert!(message.contains("no project or workstream"), "{message}");
        assert!(!message.contains("could not be read"), "{message}");
    }

    #[test]
    fn a_move_to_another_workstream_without_a_name_says_unknown_never_the_old_name() {
        let mut moved = ev("m1", 50, "run_moved", "run_a", None);
        moved.workstream_id = Some("ws_2".into());
        moved.workstream_name = None;
        let events = [
            ev("e1", 10, "run_launched", "run_a", Some("running")),
            moved,
        ];
        let out = summarize(&events, 0, true, 0, 100);
        assert_eq!(out.workstreams[0].workstream_id, "ws_2");
        assert_eq!(out.workstreams[0].workstream_name, Known(None));
        // The project did not change, so its stored name stays.
        assert_eq!(out.workstreams[0].project_name, Known(Some("Proj".into())));
        // A different project takes the event's name too.
        let mut elsewhere = ev("m2", 60, "run_moved", "run_a", None);
        elsewhere.project_id = Some("proj_2".into());
        elsewhere.project_name = None;
        let events = [
            ev("e1", 10, "run_launched", "run_a", Some("running")),
            elsewhere,
        ];
        let out = summarize(&events, 0, true, 0, 100);
        assert_eq!(out.workstreams[0].project_id, "proj_2");
        assert_eq!(out.workstreams[0].project_name, Known(None));
    }

    #[test]
    fn a_move_within_the_same_workstream_keeps_its_name_and_a_named_move_renames() {
        let mut same = ev("m1", 50, "run_moved", "run_a", None);
        same.workstream_name = None;
        same.project_name = Some("  ".into());
        let events = [ev("e1", 10, "run_launched", "run_a", Some("running")), same];
        let out = summarize(&events, 0, true, 0, 100);
        assert_eq!(out.workstreams[0].workstream_id, "ws_1");
        assert_eq!(
            out.workstreams[0].workstream_name,
            Known(Some("Work".into()))
        );
        assert_eq!(out.workstreams[0].project_name, Known(Some("Proj".into())));
        let mut named = ev("m2", 60, "run_moved", "run_a", None);
        named.workstream_id = Some("ws_3".into());
        named.workstream_name = Some("Third".into());
        let events = [
            ev("e1", 10, "run_launched", "run_a", Some("running")),
            named,
        ];
        let out = summarize(&events, 0, true, 0, 100);
        assert_eq!(
            out.workstreams[0].workstream_name,
            Known(Some("Third".into()))
        );
    }

    #[test]
    fn the_path_and_hidden_set_taken_under_the_lock_hide_what_ledger_read_hides() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(store.ledger_path())
            .unwrap();
        for id in ["q1", "q2"] {
            let mut event = ev(id, 100, "question_asked", "run_a", Some("x"));
            event.project_id = Some(project.id.clone());
            event.workstream_id = Some(ws.id.clone());
            writeln!(file, "{}", serde_json::to_string(&event).unwrap()).unwrap();
        }
        store.delete_ledger_event("q2").unwrap();
        // What the handler captures under the lock, then reads outside it.
        let (path, deleted) = (store.ledger_path(), store.history_deletions());
        let mut outside = crate::ledger::read_if_present(&path).unwrap().unwrap();
        outside.events.retain(|e| !deleted.contains(&e.id));
        let inside = store.ledger_read().unwrap();
        let ids = |events: &[LedgerEvent]| events.iter().map(|e| e.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&outside.events), ids(&inside.events));
        assert!(!ids(&outside.events).contains(&"q2".to_string()));
    }
}
