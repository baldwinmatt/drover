//! Compact owner-facing run records. Full launch instructions stay in RunView.
use crate::state::*;
use serde::{Deserialize, Serialize};
#[derive(Debug, Serialize, Deserialize)]
pub struct RunSummary {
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
    pub launch_prompt_outcome: Option<InputOutcome>,
    pub delivery_acknowledgements: std::collections::BTreeSet<String>,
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
        }
    }
}
impl From<crate::daemon::RunView> for RunSummary {
    fn from(view: crate::daemon::RunView) -> Self {
        let r = view.run;
        Self {
            proven_never_started: r.proven_never_started(),
            claim_release_pending: r.source_release_pending(),
            herdr_target: r.herdr_target,
            archived_ms: r.archived_ms,
            completed_ms: r.completed_ms,
            agent_kind: r.agent_kind,
            kind_number: r.kind_number,
            custom_name: r.custom_name,
            source_request_id: r.source_request_id,
            source_stage: r.source_stage,
            workflow_request_id: r.workflow_request_id,
            launch_prompt_outcome: r.launch_prompt_outcome,
            delivery_acknowledgements: r.delivery_acknowledgements,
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

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunFilter {
    #[serde(default)]
    pub attention: bool,
    pub workstream_id: Option<String>,
    pub host: Option<String>,
    pub map_id: Option<String>,
    pub search: Option<String>,
}
impl RunFilter {
    fn matches(&self, run: &Run) -> bool {
        self.workstream_id.as_ref().is_none_or(|id| &run.workstream_id==id)
        && self.host.as_ref().is_none_or(|id| &run.host==id)
        && self.map_id.as_ref().is_none_or(|id| run.source_preview.as_ref().is_some_and(|p| matches!(&p.source,crate::planning::RunSource::Map {map_id,..} if map_id==id)))
    }
}
#[derive(Serialize, Deserialize)]
struct Cursor {
    version: u8,
    high_water: usize,
    prefix: String,
    offset: usize,
    filter: RunFilter,
}
pub(crate) struct Selection {
    pub indices: Vec<usize>,
    pub total: usize,
    pub next_cursor: Option<String>,
}
/// The immutable prefix fixes membership; current status/name values remain live.
/// Reject a replaced/reordered source instead of silently skipping records.
pub(crate) fn select(
    runs: &[Run],
    cursor: Option<&str>,
    limit: Option<usize>,
    filter: &RunFilter,
    search_matches: Option<&std::collections::HashSet<String>>,
    attention: Option<&std::collections::HashSet<String>>,
) -> anyhow::Result<Selection> {
    let limit = limit.unwrap_or(50);
    anyhow::ensure!(
        (1..=200).contains(&limit),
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
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    for run in prefix
        .iter()
        .filter(|r| filter.matches(r) && search_matches.is_none_or(|ids| ids.contains(&r.id)))
    {
        hash.update(&(run.id.len() as u64).to_be_bytes());
        hash.update(run.id.as_bytes());
        hash.update(&run.created_ms.to_be_bytes());
    }
    let stamp: String = hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let offset = cursor.as_ref().map_or(0, |c| c.offset);
    anyhow::ensure!(
        cursor.as_ref().is_none_or(|c| c.version == 1
            && c.prefix == stamp
            && c.offset <= high_water
            && &c.filter == filter),
        "run source or cursor changed; restart pagination"
    );
    let mut indices: Vec<usize> = (0..high_water)
        .filter(|&i| {
            filter.matches(&runs[i]) && search_matches.is_none_or(|ids| ids.contains(&runs[i].id))
        })
        .collect();
    indices.sort_by(|&a, &b| {
        (runs[b].created_ms, &runs[b].id).cmp(&(runs[a].created_ms, &runs[a].id))
    });
    let total = indices.len();
    let mut selected = Vec::new();
    let mut next = offset;
    for i in indices.into_iter().skip(offset) {
        next += 1;
        if attention.is_none_or(|ids| ids.contains(&runs[i].id)) {
            selected.push(i);
        }
        if selected.len() == limit {
            break;
        }
    }
    let indices = selected;
    let next_cursor = (next < total)
        .then(|| {
            serde_json::to_string(&Cursor {
                version: 1,
                high_water,
                prefix: stamp,
                offset: next,
                filter: filter.clone(),
            })
        })
        .transpose()?;
    Ok(Selection {
        indices,
        total,
        next_cursor,
    })
}
