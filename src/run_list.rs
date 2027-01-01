//! Compact owner-facing run records. Full launch instructions stay in RunView.
use crate::state::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
#[derive(Debug, Serialize, Deserialize)]
pub struct RunSummary {
    pub completion_outcome: Option<crate::state::CompletionOutcome>,
    pub completion_verified: bool,
    pub completion_problem: bool,
    pub auto_close: crate::auto_close::Summary,
    pub native_request_pending: bool,
    pub exited_approval_pending: bool,
    pub exit_claim_attention: bool,
    pub exited_ms: Option<u64>,
    /// An Exit was verified: the run counts as closed.
    #[serde(default)]
    pub closed_by_exit: bool,
    /// What happened to the pane and the archive after a verified Exit.
    #[serde(default)]
    pub exit_closure: Option<crate::state::ExitClosure>,
    pub control_unsettled: bool,
    pub last_control: Option<crate::run_controls::Attempt>,
    pub herdr_target: Option<crate::herdr::HerdrTarget>,
    pub archived_ms: Option<u64>,
    pub completed_ms: Option<u64>,
    pub proven_never_started: bool,
    /// A failed Map run whose ticket claim is not yet released or abandoned.
    #[serde(default)]
    pub claim_release_pending: bool,
    pub agent_kind: AgentKind,
    pub kind_number: u64,
    pub custom_name: Option<String>,
    pub source_request_id: Option<String>,
    pub source_stage: Option<crate::planning::SourceStage>,
    pub workflow_request_id: Option<String>,
    pub predecessor_run_id: Option<String>,
    /// The run that adopted this run's pane after its conversation was cleared.
    #[serde(default)]
    pub replaced_by: Option<String>,
    /// The run this one replaced in the same pane.
    #[serde(default)]
    pub replaces: Option<String>,
    pub launch_prompt_outcome: Option<InputOutcome>,
    pub delivery_acknowledgements: std::collections::BTreeSet<String>,
    /// Request IDs of owner prompts whose delivery is unknown and not dismissed. No bodies.
    #[serde(default)]
    pub owner_prompt_unknown: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<crate::waits::Wait>,
    pub attention_since_ms: Option<u64>,
    pub id: String,
    pub workstream_id: String,
    pub cli: String,
    pub cwd: String,
    pub status: RunStatus,
    pub detail: String,
    pub herdr_session: String,
    pub pane_id: Option<String>,
    pub terminal_id: Option<String>,
    pub created_ms: u64,
    pub adopted: bool,
    pub agent_session: Option<String>,
    pub reported_status: Option<String>,
    pub reported_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_parts: Option<Box<StatusParts>>,
    #[serde(default)]
    pub ticket_gate: Option<TicketGate>,
    pub awaiting_owner: Option<String>,
    pub trust_decision: Option<TrustDecision>,
    pub host: String,
    pub spoke_id: Option<String>,
    pub source: Option<RunSourceSummary>,
    pub verification: crate::verify::Verification,
    pub trust_request_id: Option<String>,
    pub native_blocked: bool,
}
/// Only the identities needed to navigate; full references remain in details.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunSourceSummary {
    Map {
        map_id: String,
        ticket: u32,
    },
    Document {
        artifact_id: String,
        attachment_id: String,
    },
    Commander {
        map_id: String,
    },
}
impl From<crate::planning::RunSource> for RunSourceSummary {
    fn from(source: crate::planning::RunSource) -> Self {
        match source {
            crate::planning::RunSource::Map { map_id, ticket, .. } => Self::Map { map_id, ticket },
            crate::planning::RunSource::Document {
                artifact_id,
                attachment_id,
                ..
            } => Self::Document {
                artifact_id,
                attachment_id,
            },
            crate::planning::RunSource::Commander { map_id, .. } => Self::Commander { map_id },
        }
    }
}
impl From<crate::daemon::RunView> for RunSummary {
    fn from(view: crate::daemon::RunView) -> Self {
        let r = view.run;
        Self {
            proven_never_started: r.proven_never_started(),
            claim_release_pending: r.source_release_pending(),
            completion_outcome: r.completion_outcome,
            completion_verified: r.successfully_completed(),
            completion_problem: r.completion_needs_attention(),
            auto_close: (&r.auto_close).into(),
            native_request_pending: r.pending_native_approval(),
            exited_approval_pending: r.pending_exited_approval(),
            exit_claim_attention: view.exit_claim_attention,
            exited_ms: r.exited_ms,
            closed_by_exit: r.closed_by_exit(),
            exit_closure: r.exit_closure.clone(),
            control_unsettled: r.controls_unsettled(),
            last_control: r.control_actions.last().cloned(),
            herdr_target: r.herdr_target,
            archived_ms: r.archived_ms,
            completed_ms: r.completed_ms,
            agent_kind: r.agent_kind,
            kind_number: r.kind_number,
            custom_name: r.custom_name,
            source_request_id: r.source_request_id,
            source_stage: r.source_stage,
            workflow_request_id: r.workflow_request_id,
            predecessor_run_id: r.predecessor_run_id,
            replaced_by: r.replaced_by,
            replaces: r.replaces,
            launch_prompt_outcome: r.launch_prompt_outcome,
            delivery_acknowledgements: r.delivery_acknowledgements,
            owner_prompt_unknown: view.owner_prompt_unknown,
            waits: view.waits,
            attention_since_ms: r.attention_since_ms,
            id: r.id,
            workstream_id: r.workstream_id,
            cli: r.cli,
            cwd: r.cwd,
            status: r.status,
            detail: r.detail,
            herdr_session: r.herdr_session,
            pane_id: r.pane_id,
            terminal_id: r.terminal_id,
            created_ms: r.created_ms,
            adopted: r.adopted,
            agent_session: r.agent_session,
            reported_status: r.reported_status,
            reported_ms: r.reported_ms,
            status_parts: r.status_parts,
            ticket_gate: r.ticket_gate,
            awaiting_owner: r.awaiting_owner,
            trust_decision: r.trust_decision,
            host: r.host,
            spoke_id: r.spoke_id,
            source: r.source_preview.map(|p| p.source.into()),
            verification: view.verification,
            trust_request_id: view.trust_request_id,
            native_blocked: view.native_blocked,
        }
    }
}

/// Runs in a page when the reader names no limit.
pub(crate) const DEFAULT_PAGE: usize = 50;
/// The most runs one page may hold.
pub(crate) const LARGEST_PAGE: usize = 200;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunFilter {
    #[serde(default)]
    pub attention: bool,
    pub workstream_id: Option<String>,
    pub host: Option<String>,
    pub map_id: Option<String>,
    pub search: Option<String>,
    /// Only these runs, unless empty. An unknown ID selects nothing.
    // Skipped when empty so that cursors issued without it stay valid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    /// Leave out archived runs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unarchived: bool,
    /// Order by this column over every matching run. Newest first without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<SortColumn>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub descending: bool,
}

/// A sortable column of the All agent runs page.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SortColumn {
    Name,
    Project,
    Workstream,
    State,
    Report,
    Cli,
}

/// What a run is ordered by in one column.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SortValue {
    /// Case-folded text split so that embedded numbers order by value.
    Text(Vec<(String, u128)>),
    Time(u64),
}

/// "Agent 2" orders before "Agent 10".
fn natural(text: &str) -> SortValue {
    let lower = text.to_lowercase();
    let mut rest = lower.as_str();
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let digits_at = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let (words, tail) = rest.split_at(digits_at);
        let words_at = tail
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(tail.len());
        let (digits, after) = tail.split_at(words_at);
        // 0 stands for "no digits", so every number, zero included, orders after it.
        let number = match digits {
            "" => 0,
            digits => digits
                .parse::<u128>()
                .map_or(u128::MAX, |n| n.saturating_add(1)),
        };
        parts.push((words.to_owned(), number));
        rest = after;
    }
    SortValue::Text(parts)
}

/// A run's state in words, mirroring `STATUS` in `src/ui/script-state.js`.
pub(crate) fn status_label(
    status: RunStatus,
    exited_ms: Option<u64>,
    awaiting_owner: bool,
) -> &'static str {
    match status {
        _ if exited_ms.is_some() => "Exited",
        RunStatus::Launching if awaiting_owner => "Waiting for owner",
        RunStatus::Launching => "Launching",
        RunStatus::Running => "Running",
        RunStatus::Failed => "Failed",
        RunStatus::Unknown => "Launch outcome unknown",
    }
}

/// Each run's value in `column`. A run without one is absent and orders last.
pub(crate) fn sort_values(data: &StateData, column: SortColumn) -> HashMap<&str, SortValue> {
    let workstreams: HashMap<&str, _> = data
        .workstreams
        .iter()
        .map(|w| (w.id.as_str(), w))
        .collect();
    let projects: HashMap<&str, _> = data.projects.iter().map(|p| (p.id.as_str(), p)).collect();
    data.runs
        .iter()
        .filter_map(|run| {
            let workstream = workstreams.get(run.workstream_id.as_str());
            let value = match column {
                SortColumn::Name => natural(&run.display_name()),
                SortColumn::Project => {
                    natural(&projects.get(workstream?.project_id.as_str())?.name)
                }
                SortColumn::Workstream => natural(&workstream?.name),
                SortColumn::State => natural(status_label(
                    run.status,
                    run.exited_ms,
                    run.awaiting_owner.is_some(),
                )),
                SortColumn::Report => SortValue::Time(run.reported_ms?),
                SortColumn::Cli => natural(&run.cli),
            };
            Some((run.id.as_str(), value))
        })
        .collect()
}

/// Runs whose name, ID, workstream or project contains `search`; `None` without one.
pub(crate) fn search_matches<'a>(
    data: &'a StateData,
    search: Option<&str>,
) -> Option<HashSet<&'a str>> {
    let search = search.unwrap_or("").trim().to_lowercase();
    if search.is_empty() {
        return None;
    }
    let matching = data.runs.iter().filter(|r| {
        let workstream = data.workstreams.iter().find(|w| w.id == r.workstream_id);
        let project = workstream.and_then(|w| data.projects.iter().find(|p| p.id == w.project_id));
        [r.display_name(), r.id.clone()]
            .into_iter()
            .chain(
                workstream
                    .into_iter()
                    .flat_map(|w| [w.name.clone(), w.slug.clone()]),
            )
            .chain(
                project
                    .into_iter()
                    .flat_map(|p| [p.name.clone(), p.slug.clone()]),
            )
            .any(|name| name.to_lowercase().contains(&search))
    });
    Some(matching.map(|r| r.id.as_str()).collect())
}
impl RunFilter {
    pub(crate) fn matches(&self, run: &Run) -> bool {
        (self.ids.is_empty() || self.ids.contains(&run.id))
            && self
                .workstream_id
                .as_ref()
                .is_none_or(|id| &run.workstream_id == id)
            && (!self.unarchived || run.archived_ms.is_none())
            && self.host.as_ref().is_none_or(|id| &run.host == id)
            && self.map_id.as_ref().is_none_or(|id| {
                run.source_preview
                    .as_ref()
                    .is_some_and(|p| p.source.linked_map() == Some(id.as_str()))
            })
    }
}
#[derive(Serialize, Deserialize)]
struct Cursor {
    version: u8,
    high_water: usize,
    prefix: String,
    offset: usize,
    /// Digest of the filter plus search text: a long search must still page.
    filter: String,
}
fn filter_digest(filter: &RunFilter) -> anyhow::Result<String> {
    Ok(crate::json_sha256_hex(filter)?)
}
pub(crate) struct Selection {
    pub indices: Vec<usize>,
    pub total: usize,
    pub next_cursor: Option<String>,
}
/// The immutable prefix fixes membership; current status/name values remain live.
/// Reject a replaced or reordered source instead of silently skipping records.
/// `sort_values` carries the values of `filter.sort`.
pub(crate) fn select(
    runs: &[Run],
    cursor: Option<&str>,
    limit: Option<usize>,
    filter: &RunFilter,
    search_matches: Option<&HashSet<&str>>,
    attention: Option<&HashSet<String>>,
    sort_values: Option<&HashMap<&str, SortValue>>,
) -> anyhow::Result<Selection> {
    let limit = limit.unwrap_or(DEFAULT_PAGE);
    anyhow::ensure!(
        (1..=LARGEST_PAGE).contains(&limit),
        "run page limit must be between 1 and 200"
    );
    let cursor: Option<Cursor> = cursor
        .map(|value| {
            anyhow::ensure!(
                value.len() <= 1024,
                "invalid run cursor; restart pagination"
            );
            Ok(serde_json::from_str(value)?)
        })
        .transpose()?;
    let high_water = cursor.as_ref().map_or(runs.len(), |c| c.high_water);
    let prefix = runs
        .get(..high_water)
        .ok_or_else(|| anyhow::anyhow!("run source changed; restart pagination"))?;
    let mut indices: Vec<usize> = (0..prefix.len())
        .filter(|&i| {
            filter.matches(&runs[i])
                && search_matches.is_none_or(|ids| ids.contains(runs[i].id.as_str()))
        })
        .collect();
    let value = |i: usize| sort_values.and_then(|values| values.get(runs[i].id.as_str()));
    indices.sort_by(|&a, &b| {
        let by_column = match (value(a), value(b)) {
            (Some(x), Some(y)) if filter.descending => y.cmp(x),
            (Some(x), Some(y)) => x.cmp(y),
            (x, y) => y.is_some().cmp(&x.is_some()),
        };
        by_column
            .then_with(|| (runs[b].created_ms, &runs[b].id).cmp(&(runs[a].created_ms, &runs[a].id)))
    });
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    for run in indices.iter().map(|&i| &runs[i]) {
        hash.update(&(run.id.len() as u64).to_be_bytes());
        hash.update(run.id.as_bytes());
        hash.update(&run.created_ms.to_be_bytes());
    }
    let stamp = crate::hex(hash.finish().as_ref());
    let digest = filter_digest(filter)?;
    let offset = cursor.as_ref().map_or(0, |c| c.offset);
    anyhow::ensure!(
        cursor.as_ref().is_none_or(|c| c.version == 1
            && c.prefix == stamp
            && c.offset <= high_water
            && c.filter == digest),
        "run source or cursor changed; restart pagination"
    );
    let wanted = |i: usize| attention.is_none_or(|ids| ids.contains(&runs[i].id));
    // Total and the continuation cursor count only runs that can be returned.
    let total = indices.iter().filter(|&&i| wanted(i)).count();
    let mut selected = Vec::new();
    let mut next = offset;
    for &i in indices.iter().skip(offset) {
        next += 1;
        if wanted(i) {
            selected.push(i);
        }
        if selected.len() == limit {
            break;
        }
    }
    let more = indices.iter().skip(next).any(|&i| wanted(i));
    let indices = selected;
    let next_cursor = more
        .then(|| {
            serde_json::to_string(&Cursor {
                version: 1,
                high_water,
                prefix: stamp,
                offset: next,
                filter: digest,
            })
        })
        .transpose()?;
    Ok(Selection {
        indices,
        total,
        next_cursor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn runs(count: usize) -> Vec<Run> {
        let dir = tempfile::tempdir().unwrap();
        let mut s = crate::state::Store::open(dir.path().join("s.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        for _ in 0..count {
            s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        }
        s.data.runs.clone()
    }
    #[test]
    fn named_ids_select_only_the_runs_that_exist() {
        let runs = runs(3);
        let filter = RunFilter {
            ids: vec![runs[1].id.clone(), "run_missing".into()],
            ..Default::default()
        };
        let page = select(&runs, None, None, &filter, None, None, None).unwrap();
        assert_eq!((page.indices, page.total), (vec![1], 1));
    }
    #[test]
    fn a_long_search_still_pages() {
        // F4 #6: the cursor once embedded the whole filter and outgrew 1024 bytes.
        let runs = runs(6);
        let filter = RunFilter {
            search: Some("x".repeat(3000)),
            ..RunFilter::default()
        };
        let first = select(&runs, None, Some(2), &filter, None, None, None).unwrap();
        let cursor = first.next_cursor.unwrap();
        assert!(cursor.len() <= 1024, "{}", cursor.len());
        let second = select(&runs, Some(&cursor), Some(2), &filter, None, None, None).unwrap();
        assert_eq!(second.indices.len(), 2);
        // A different filter is still refused.
        let other = RunFilter {
            search: Some("y".into()),
            ..RunFilter::default()
        };
        assert!(select(&runs, Some(&cursor), Some(2), &other, None, None, None).is_err());
    }
    #[test]
    fn attention_pages_count_and_continue_only_over_matching_runs() {
        let runs = runs(6);
        let filter = RunFilter {
            attention: true,
            ..RunFilter::default()
        };
        let all = select(
            &runs,
            None,
            Some(50),
            &RunFilter::default(),
            None,
            None,
            None,
        )
        .unwrap();
        let id = |n: usize| runs[all.indices[n]].id.clone();
        // Only the first two of six match: no trailing empty page.
        let early: HashSet<String> = [id(0), id(1)].into();
        let page = select(&runs, None, Some(2), &filter, None, Some(&early), None).unwrap();
        assert_eq!(page.indices.len(), 2);
        assert_eq!(page.total, 2);
        assert!(page.next_cursor.is_none());
        // A later match still continues, and the last page ends the walk.
        let late: HashSet<String> = [id(0), id(1), id(5)].into();
        let first = select(&runs, None, Some(2), &filter, None, Some(&late), None).unwrap();
        assert_eq!(first.total, 3);
        let second = select(
            &runs,
            first.next_cursor.as_deref(),
            Some(2),
            &filter,
            None,
            Some(&late),
            None,
        )
        .unwrap();
        assert_eq!(second.indices.len(), 1);
        assert!(second.next_cursor.is_none());
    }
    #[test]
    fn names_order_by_the_value_of_their_numbers() {
        assert!(natural("Agent 2") < natural("agent 10"));
        assert!(natural("Agent") < natural("Agent 0"));
        assert!(natural("a2b") < natural("a2c"));
    }
    #[test]
    fn a_sort_covers_every_page_and_runs_without_a_value_come_last() {
        let runs = runs(5);
        // Runs 1, 3 and 4 have reported; 0 and 2 never did.
        let values: HashMap<&str, SortValue> = [(1, 10), (3, 30), (4, 20)]
            .map(|(i, at)| (runs[i].id.as_str(), SortValue::Time(at)))
            .into();
        for (descending, reported) in [(false, [1, 4, 3]), (true, [3, 4, 1])] {
            let filter = RunFilter {
                sort: Some(SortColumn::Report),
                descending,
                ..RunFilter::default()
            };
            let mut cursor = None;
            let mut walked = Vec::new();
            loop {
                let page = select(
                    &runs,
                    cursor.as_deref(),
                    Some(2),
                    &filter,
                    None,
                    None,
                    Some(&values),
                )
                .unwrap();
                walked.extend(page.indices);
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            assert_eq!(walked[..3], reported);
            let mut unreported = walked[3..].to_vec();
            unreported.sort();
            assert_eq!(unreported, [0, 2]);
        }
    }
    #[test]
    fn a_page_cursor_is_refused_once_the_sorted_order_moved() {
        let runs = runs(3);
        let filter = RunFilter {
            sort: Some(SortColumn::Report),
            ..RunFilter::default()
        };
        let order = |times: [u64; 3]| -> HashMap<&str, SortValue> {
            runs.iter()
                .zip(times)
                .map(|(r, at)| (r.id.as_str(), SortValue::Time(at)))
                .collect()
        };
        let page = |cursor, values: &HashMap<&str, SortValue>| {
            select(&runs, cursor, Some(1), &filter, None, None, Some(values))
        };
        let first = page(None, &order([1, 2, 3])).unwrap();
        assert!(page(first.next_cursor.as_deref(), &order([3, 2, 1])).is_err());
    }
}
#[cfg(test)]
mod digest_tests {
    #[test]
    fn filter_digest_is_stable_for_existing_cursors() {
        assert_eq!(
            super::filter_digest(&super::RunFilter::default()).unwrap(),
            "f48a2c77b280ba2c892efa69afd7f9ab22f490c1a40c4f4ee4947f3792d44bfb"
        );
    }
}
