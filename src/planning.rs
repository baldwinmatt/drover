//! Authoritative Markdown maps and source-seeded, confirmed launches.
//! Source I/O runs on the execution host; durable hub records contain metadata only.
use crate::state::{now_ms, StateData, Store};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// Supported size of any one map or ticket source; covers reads, claim/decision
/// writes and launch preparation. Larger files are never truncated.
const MAX_FILE: u64 = 128 * 1024;
/// Aggregate source bytes read for one snapshot; tickets past it are unreadable.
const MAX_SNAPSHOT_BYTES: u64 = 4 * 1024 * 1024;
/// A claim adds `Drover claim: <token>` (token at most 100 bytes, CRLF) and turns
/// `open` into `claimed`; a ticket must leave this much room to be claimable.
const CLAIM_HEADROOM: u64 = 128;
/// Hard ceiling for reading a ticket that already holds a claim or decision and
/// has since outgrown `MAX_FILE`. Only release and decision completion use it,
/// and they never write a file larger than the one they read.
const RECOVERY_CEILING: u64 = 1024 * 1024;
const MAX_TICKETS: usize = 128;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanningData {
    #[serde(default)]
    pub decisions: BTreeMap<String, DecisionRecord>,
    pub maps: Vec<TrackedMap>,
    pub project_workstreams: BTreeMap<String, String>,
    /// Ticket numbers whose identity changed while claims, runs or decisions
    /// still point at the old ticket. Keyed by map ID, then ticket number.
    #[serde(default)]
    pub reconciliations: BTreeMap<String, BTreeMap<u32, TicketReconciliation>>,
    /// Registrations the owner permanently detached, keyed by their retired map
    /// ID. Runs that named the map keep reading "detached map: <title>", and the
    /// ID can never be registered again, so nothing rebinds to a later registration.
    #[serde(default)]
    pub detached: BTreeMap<String, DetachedMap>,
}
impl PlanningData {
    /// The registered map with this ID, or "unknown map".
    pub(crate) fn map(&self, id: &str) -> Result<&TrackedMap> {
        self.maps.iter().find(|m| m.id == id).context("unknown map")
    }
    pub(crate) fn map_mut(&mut self, id: &str) -> Result<&mut TrackedMap> {
        self.maps
            .iter_mut()
            .find(|m| m.id == id)
            .context("unknown map")
    }
}
const MAX_DETACHED_MAPS: usize = 1024;
const MAX_DETACHED_TITLE: usize = 200;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DetachedMap {
    pub project_id: String,
    pub title: String,
    pub at_ms: u64,
}
/// Owner archive of a registration: reversible, hub state only.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MapArchive {
    pub at_ms: u64,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MapAction {
    Archive,
    Restore,
    Detach,
}
/// Mirrors the run archive blocker: `run_id` names the linked run (or the
/// pending decision request) that must be settled first.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MapBlocker {
    pub run_id: String,
    pub reason: String,
}
pub const MAP_LIFECYCLE_NOTICE: &str =
    "The source file is not touched. No pane receives input and no ticket changes; a ticket Drover held a claim on stays claimed in the source until you free it there.";
/// What an owner action would affect, bound to the registration it was read from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MapLifecyclePreview {
    pub map_id: String,
    pub action: MapAction,
    pub registration_revision: u64,
    pub title: String,
    pub host: String,
    pub source_path: String,
    pub runs: usize,
    pub attachments: usize,
    pub claims: usize,
    /// Claims on finished runs that Detach releases; zero for the other actions.
    pub claims_released: usize,
    /// Linked runs that are not finished; any entry blocks Archive and Detach.
    pub blockers: Vec<MapBlocker>,
    pub notice: String,
}
/// Evidence that a reused ticket number is a different ticket than the one
/// existing work was started against. Nothing is rebound; history is kept.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TicketReconciliation {
    pub old_path: String,
    pub old_title: String,
    pub new_path: String,
    pub new_title: String,
    pub since_ms: u64,
    pub run_ids: Vec<String>,
    pub decision_ids: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MapSource {
    pub host: String,
    pub checkout: String,
    pub path: String,
    pub spoke_id: Option<String>,
    pub herdr_session: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrackedMap {
    pub id: String,
    pub project_id: String,
    pub source: MapSource,
    pub default_workstream_id: Option<String>,
    pub snapshot: Option<MapSnapshot>,
    pub unavailable: Option<String>,
    pub last_checked_ms: u64,
    /// Start of the current nonempty frontier; only a verified empty read clears it.
    #[serde(default)]
    pub attention_since_ms: Option<u64>,
    /// Age of an outage when there was no nonempty frontier to inherit.
    #[serde(default)]
    pub source_problem_since_ms: Option<u64>,
    pub retired_numbers: BTreeSet<u32>,
    /// Identity evidence for new retirements; old number-only records stay reserved.
    #[serde(default)]
    pub retired_tickets: BTreeMap<u32, (String, String)>,
    #[serde(default)]
    pub location_binding: Option<String>,
    #[serde(default)]
    pub registration_revision: u64,
    /// An archived map is frozen: no refresh, dispatch or decision, and no
    /// "Needs you" item. Everything else is kept as it was.
    #[serde(default)]
    pub archive: Option<MapArchive>,
}
impl TrackedMap {
    /// Backfill old records from their last valid observation, never from restart time.
    pub fn migrate_attention_age(&mut self) -> bool {
        let before = (self.attention_since_ms, self.source_problem_since_ms);
        if let Some(snapshot) = self
            .snapshot
            .as_ref()
            .filter(|snapshot| snapshot.tickets.iter().any(MapTicket::frontier))
        {
            self.attention_since_ms.get_or_insert(snapshot.read_ms);
        }
        if self.unavailable.is_some() && self.source_problem_since_ms.is_none() {
            self.source_problem_since_ms =
                Some(self.attention_since_ms.unwrap_or(self.last_checked_ms));
        }
        before != (self.attention_since_ms, self.source_problem_since_ms)
    }

    fn source_problem(&mut self, message: String) {
        self.unavailable = Some(message);
        self.source_problem_since_ms.get_or_insert_with(now_ms);
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionAuthority {
    pub registration: MapSource,
    pub registration_revision: u64,
    pub checkout: String,
    pub location: String,
}
impl DecisionAuthority {
    pub fn for_map(map: &TrackedMap) -> Result<Self> {
        let snapshot = map
            .snapshot
            .as_ref()
            .context("map has no verified source")?;
        Ok(Self {
            registration: map.source.clone(),
            registration_revision: map.registration_revision,
            checkout: snapshot.checkout.clone(),
            location: snapshot.location.clone(),
        })
    }
    pub fn same_authority(&self, other: &Self) -> bool {
        self.registration.host == other.registration.host
            && self.registration.spoke_id == other.registration.spoke_id
            && self.registration_revision == other.registration_revision
            && self.checkout == other.checkout
            && self.location == other.location
    }
    pub fn validate(&self, map: &TrackedMap) -> Result<()> {
        ensure!(
            self.same_authority(&Self::for_map(map)?),
            "decision authority changed; the saved answer remains bound to its original source"
        );
        Ok(())
    }
}
#[derive(Debug)]
pub struct DecisionRefused(pub String);
impl std::fmt::Display for DecisionRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for DecisionRefused {}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionOutcome {
    Committed,
    Refused { error: String },
    Uncertain { error: String },
}
/// Only immutable authority and hashes are durable; the private answer is not.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionRecord {
    pub map_id: String,
    pub ticket: u32,
    pub authority: DecisionAuthority,
    pub revision: String,
    pub answer_hash: String,
    pub legacy_hash: String,
    pub phase: DecisionPhase,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionPhase {
    Prepared,
    Sending,
    Committed,
    Refused,
    Uncertain,
}
impl DecisionRecord {
    pub fn new(
        map_id: &str,
        ticket: u32,
        authority: DecisionAuthority,
        revision: String,
        answer: &str,
    ) -> Self {
        Self {
            map_id: map_id.into(),
            ticket,
            authority,
            revision,
            answer_hash: decision_digest(answer.trim().as_bytes()),
            legacy_hash: legacy_decision_digest(answer.trim().as_bytes()),
            phase: DecisionPhase::Prepared,
        }
    }
    fn same_intent(&self, other: &Self) -> bool {
        self.map_id == other.map_id
            && self.ticket == other.ticket
            && self.authority.same_authority(&other.authority)
            && self.revision == other.revision
            && self.answer_hash == other.answer_hash
            && self.legacy_hash == other.legacy_hash
    }
    pub fn unsettled(&self) -> bool {
        matches!(
            self.phase,
            DecisionPhase::Sending | DecisionPhase::Uncertain
        )
    }
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionMarkers {
    Absent,
    Partial,
    Committed,
    Refused,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionReadOutcome {
    Confirmed,
    NotSent,
    Refused,
    Uncertain { error: String },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionStatus {
    pub request_id: String,
    pub record: Option<DecisionRecord>,
    pub outcome: DecisionReadOutcome,
    pub retry_allowed: bool,
}
pub fn source_error(error: anyhow::Error) -> crate::herdr::HerdrError {
    crate::herdr::HerdrError {
        kind: if error.is::<DecisionRefused>() {
            "decision_refused"
        } else {
            "source_unavailable"
        }
        .into(),
        message: format!("{error:#}"),
    }
}
/// An unchanged map's `read_ms` is rewritten at most this often.
const READ_REFRESH_MS: u64 = 60_000;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MapSnapshot {
    pub checkout: String,
    pub location: String,
    pub title: String,
    pub revision: String,
    pub read_ms: u64,
    pub tickets: Vec<MapTicket>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MapTicket {
    /// Fresh parser evidence; legacy snapshots cannot establish an Answer.
    #[serde(default)]
    pub has_answer: bool,
    #[serde(default)]
    pub review_before_close: bool,
    #[serde(default)]
    pub content_hash: String,
    pub number: u32,
    pub title: String,
    pub path: String,
    pub kind: String,
    pub status: String,
    pub blockers: Vec<u32>,
    pub owner_decision: bool,
    pub claim: Option<String>,
    pub reason: Option<String>,
    pub decision_since_ms: Option<u64>,
    /// Set by the hub when `claim` is the request ID of a linked run of this
    /// map. A claim Drover cannot tie to a run is someone else's, or stale.
    #[serde(default)]
    pub drover_claim: bool,
    /// The row's title is the generic placeholder Drover made because its file
    /// gave none, not text read from the file. Set only by the reader; the hub
    /// clears it once it has carried the last-seen title over, so it is never
    /// persisted. Serialized only when set, to survive the hop from a source
    /// worker or spoke to the hub.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub placeholder_title: bool,
}
impl MapTicket {
    /// True for a row Drover could not read in full: too large, not UTF-8 or past
    /// the snapshot budget. A held claim stays visible on such a row (status
    /// `claimed`), so the reason, not the status, marks it.
    pub fn is_unreadable(&self) -> bool {
        self.status == "unreadable"
            || self
                .reason
                .as_deref()
                .is_some_and(|r| r.starts_with("unreadable:"))
    }
    pub fn frontier(&self) -> bool {
        self.status == "open"
            && self.claim.is_none()
            && (self.reason.is_none() || self.reason.as_deref() == Some("needs owner decision"))
    }

    /// True while the owner's answer to this ticket is still owed: an unclaimed
    /// frontier row, or one a linked Drover run of this map holds. An external or
    /// stale claim is not ours to resolve over. Only a recorded decision ends it.
    pub fn decision_pending(&self) -> bool {
        self.owner_decision
            && (self.frontier()
                || (self.drover_claim
                    && self.status == "claimed"
                    && self.claim.is_some()
                    && self.reason.as_deref() == Some("claimed")))
    }

    pub fn dispatch_eligible(&self) -> bool {
        self.frontier()
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceRequest {
    Map {
        map_id: String,
        ticket: u32,
    },
    Document {
        attachment_id: String,
    },
    /// The map's build commander. It claims no ticket.
    Commander {
        map_id: String,
    },
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceOptions {
    #[serde(default)]
    pub agent_kind: Option<crate::state::AgentKind>,
    pub workstream_id: Option<String>,
    pub workflow_id: Option<String>,
    pub host: Option<String>,
    pub cli: Option<String>,
    pub model: Option<String>,
    pub instructions: Option<String>,
    /// One-time owner task, separate from workflow instructions and source context.
    #[serde(default)]
    pub prompt: Option<String>,
}
/// Rows per batch confirmation. A fixed constant, not a setting.
pub const MAX_BATCH_ROWS: usize = 8;
/// One requested batch row: a ticket and an optional prompt appended to the
/// generated task. No per-ticket CLI, model or workstream override exists.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BatchTicket {
    pub ticket: u32,
    #[serde(default)]
    pub prompt: Option<String>,
}
/// One row of a batch preview: an ordinary single-ticket preview, or the reason
/// that ticket cannot be dispatched. It claims nothing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatchRow {
    pub ticket: u32,
    pub preview: Option<SourcePreview>,
    /// The ticket's own content digest when the row was previewed.
    pub ticket_digest: Option<String>,
    pub error: Option<String>,
}
/// Live runs on a host. Information only: there is no live-run ceiling, and a run
/// waiting on the owner is shown but not counted as live.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostLoad {
    pub live: u32,
    pub waiting: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatchPreview {
    pub rows: Vec<BatchRow>,
    pub hosts: std::collections::BTreeMap<String, HostLoad>,
}
/// Validates and orders a batch: 1..=MAX_BATCH_ROWS distinct tickets, ascending.
pub fn normalize_batch(mut tickets: Vec<BatchTicket>) -> Result<Vec<BatchTicket>> {
    ensure!(!tickets.is_empty(), "select at least one ticket");
    ensure!(
        tickets.len() <= MAX_BATCH_ROWS,
        "a batch holds at most {MAX_BATCH_ROWS} tickets"
    );
    tickets.sort_by_key(|t| t.ticket);
    ensure!(
        tickets.windows(2).all(|w| w[0].ticket != w[1].ticket),
        "each ticket may appear once in a batch"
    );
    Ok(tickets)
}
/// Live-run counts per host for the batch preview.
pub fn host_loads(data: &StateData) -> std::collections::BTreeMap<String, HostLoad> {
    let mut loads: std::collections::BTreeMap<String, HostLoad> = Default::default();
    for run in data.runs.iter().filter(|r| {
        matches!(
            r.status,
            crate::state::RunStatus::Launching | crate::state::RunStatus::Running
        )
    }) {
        let load = loads.entry(run.host.clone()).or_default();
        if run.awaiting_owner.is_some() {
            load.waiting += 1;
        } else {
            load.live += 1;
        }
    }
    loads
}
/// The previewed ticket's own content digest.
pub fn ticket_digest(data: &StateData, request: &SourceRequest) -> Result<String> {
    let SourceRequest::Map { map_id, ticket } = request else {
        bail!("batch rows are map tickets");
    };
    let map = data.planning.map(map_id)?;
    Ok(map
        .snapshot
        .as_ref()
        .context("map source has not been read")?
        .tickets
        .iter()
        .find(|t| t.number == *ticket)
        .context("unknown ticket")?
        .content_hash
        .clone())
}
/// A row still matches when everything but the whole-map revision is unchanged.
/// Claiming a sibling changes that revision, so each row re-derives its own.
pub fn same_row(expected: &SourcePreview, fresh: &SourcePreview) -> bool {
    let mut expected = expected.clone();
    if let (RunSource::Map { revision, .. }, RunSource::Map { revision: now, .. }) =
        (&mut expected.source, &fresh.source)
    {
        *revision = now.clone();
    }
    expected == *fresh
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunSource {
    Map {
        map_id: String,
        ticket: u32,
        ticket_path: String,
        revision: String,
        source: MapSource,
        registration: Box<MapSource>,
    },
    Document {
        artifact_id: String,
        attachment_id: String,
        attachment_revision: u64,
        reference: DocumentReference,
    },
    /// Drives the whole map: linked to it, but never a ticket worker.
    Commander {
        map_id: String,
        revision: String,
        source: MapSource,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DocumentReference {
    File { host: String, path: String },
    Url { url: String },
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceStage {
    Preparing,
    Claimed,
    Starting,
    Released,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourcePreview {
    pub request: SourceRequest,
    pub options: SourceOptions,
    pub source: RunSource,
    pub settings: crate::workflow::EffectiveLaunch,
    pub execution_spoke_id: Option<String>,
    pub execution_session: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SourceOperation {
    InspectArtifact {
        path: String,
    },
    LocateArtifact {
        checkout: String,
        path: String,
    },
    ReadMap {
        checkout: String,
        path: String,
    },
    Claim {
        checkout: String,
        path: String,
        ticket: u32,
        revision: String,
        token: String,
    },
    Release {
        checkout: String,
        path: String,
        ticket: u32,
        token: String,
    },
    Resolve {
        checkout: String,
        path: String,
        location: String,
        ticket: u32,
        revision: String,
        request_id: String,
        answer: String,
        /// The claim token of a linked Drover run, set only by the hub. A ticket
        /// claimed under any other token is refused. Old spokes ignore it and
        /// refuse every claimed ticket.
        #[serde(default)]
        held_claim: Option<String>,
    },
    InspectDecision {
        checkout: String,
        path: String,
        location: String,
        ticket: u32,
        request_id: String,
        answer_hash: String,
        legacy_hash: String,
    },
    CheckDocument {
        reference: DocumentReference,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<DecisionMarkers>,
    #[serde(default)]
    pub artifact_detection: Option<crate::artifacts::ArtifactDetection>,
    #[serde(default)]
    pub artifact_path: Option<String>,
    pub snapshot: Option<MapSnapshot>,
    pub readable: bool,
}

pub fn valid_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 100
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')),
        "invalid request ID"
    );
    Ok(())
}
pub(crate) fn relative(raw: &str) -> Result<&Path> {
    let p = Path::new(raw);
    ensure!(
        !raw.is_empty()
            && !raw.chars().any(char::is_control)
            && p.components().all(|c| matches!(c, Component::Normal(_))),
        "map path must be checkout-relative without dot or parent components"
    );
    ensure!(
        p.extension().is_some_and(|e| e == "md"),
        "map source must be Markdown"
    );
    Ok(p)
}
fn source_path(checkout: &str, raw: &str) -> Result<PathBuf> {
    ensure!(
        Path::new(checkout).is_absolute(),
        "checkout must be absolute"
    );
    let root = std::fs::canonicalize(checkout).context("project checkout is unavailable")?;
    let path =
        std::fs::canonicalize(root.join(relative(raw)?)).context("map source is unavailable")?;
    ensure!(
        path.starts_with(&root),
        "map source escapes its project checkout"
    );
    ensure!(
        path.to_str()
            .is_some_and(|p| !p.chars().any(char::is_control)),
        "map source path must be UTF-8 without control characters"
    );
    Ok(path)
}
/// A readable regular file this tracker supports no further: only these
/// failures isolate one ticket; unsafe or unreadable sources still fail the map.
#[derive(Debug)]
struct Unsupported(&'static str);
impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Unsupported {}
/// A ticket whose `Status:` is not one Drover supports. Only this one ticket is
/// isolated: it is shown as unreadable with the rejected value, never
/// dispatchable and never counted as resolved, and tickets that depend on it
/// stay blocked. Every other malformed field still fails the whole read.
#[derive(Debug)]
struct InvalidStatus(String);
impl std::fmt::Display for InvalidStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for InvalidStatus {}
/// The statuses a map ticket may have.
const TICKET_STATUSES: [&str; 3] = ["open", "claimed", "resolved"];
fn open_regular(path: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .context("source is not readable")?;
    ensure!(f.metadata()?.is_file(), "source must be a regular file");
    Ok(f)
}
/// Reads at most `limit` bytes; one byte more proves the source is too large,
/// whatever its encoding at the cut.
fn read_limited(f: &mut File, limit: u64, too_large: &'static str) -> Result<String> {
    let mut bytes = vec![];
    Read::by_ref(f)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .context("source is not readable")?;
    if bytes.len() as u64 > limit {
        return Err(Unsupported(too_large).into());
    }
    String::from_utf8(bytes).map_err(|_| Unsupported("source must be UTF-8 text").into())
}
fn read_text(path: &Path) -> Result<String> {
    read_limited(&mut open_regular(path)?, MAX_FILE, "source exceeds 128 KiB")
}
/// Recovery read for a ticket that held a claim or decision before it grew.
fn read_recovery(path: &Path) -> Result<String> {
    read_limited(
        &mut open_regular(path)?,
        RECOVERY_CEILING,
        "source exceeds the 1 MiB recovery ceiling",
    )
}
/// Reads at most 8 KiB of a ticket Drover cannot read in full and reports the
/// claim token its metadata header holds, if it is `claimed`. Bounded, never
/// counted as the ticket's content, and used only to keep a held claim visible.
fn header_claim(path: &Path) -> Option<String> {
    let mut f = open_regular(path).ok()?;
    let mut bytes = vec![];
    Read::by_ref(&mut f)
        .take(8 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // A cut final line could be mistaken for a field value.
    let complete = text.rfind('\n').map_or("", |i| &text[..=i]);
    if metadata(complete, "Status:").ok().flatten() != Some("claimed") {
        return None;
    }
    metadata(complete, "Drover claim:")
        .ok()
        .flatten()
        .map(str::to_owned)
}
/// Reads one ticket against what is left of the snapshot budget. Metadata
/// decides first, so an oversized file or one that cannot fit is never read.
fn read_ticket_budgeted(path: &Path, used: &mut u64) -> Result<String> {
    let mut f = open_regular(path)?;
    let len = f.metadata()?.len();
    if len > MAX_FILE {
        return Err(Unsupported("source exceeds 128 KiB").into());
    }
    let over = || Unsupported("snapshot source budget of 4 MiB exhausted");
    if *used + len > MAX_SNAPSHOT_BYTES {
        return Err(over().into());
    }
    let text = read_limited(&mut f, MAX_FILE, "source exceeds 128 KiB")?;
    // A file that grew between the metadata and the read still counts in full.
    if *used + text.len() as u64 > MAX_SNAPSHOT_BYTES {
        return Err(over().into());
    }
    *used += text.len() as u64;
    Ok(text)
}
fn digest(bytes: &[u8]) -> String {
    // A content revision guards stale previews, not an authentication primitive.
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    format!("{:016x}", h.finish())
}
fn decision_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", crate::sha256_hex(bytes))
}
/// Frozen compatibility reader for markers written by 64-bit Rust 1.95's
/// DefaultHasher: SipHash-1-3, zero keys, and Hash<[u8]>'s u64 length prefix.
/// New markers never depend on std's unspecified hash implementation.
fn legacy_decision_digest(bytes: &[u8]) -> String {
    fn round(v: &mut [u64; 4]) {
        v[0] = v[0].wrapping_add(v[1]);
        v[1] = v[1].rotate_left(13);
        v[1] ^= v[0];
        v[0] = v[0].rotate_left(32);
        v[2] = v[2].wrapping_add(v[3]);
        v[3] = v[3].rotate_left(16);
        v[3] ^= v[2];
        v[0] = v[0].wrapping_add(v[3]);
        v[3] = v[3].rotate_left(21);
        v[3] ^= v[0];
        v[2] = v[2].wrapping_add(v[1]);
        v[1] = v[1].rotate_left(17);
        v[1] ^= v[2];
        v[2] = v[2].rotate_left(32);
    }
    let mut v: [u64; 4] = [
        0x736f6d6570736575,
        0x646f72616e646f6d,
        0x6c7967656e657261,
        0x7465646279746573,
    ];
    let mut input = (bytes.len() as u64).to_le_bytes().to_vec();
    input.extend_from_slice(bytes);
    let mut chunks = input.chunks_exact(8);
    for chunk in chunks.by_ref() {
        let m = u64::from_le_bytes(chunk.try_into().unwrap());
        v[3] ^= m;
        round(&mut v);
        v[0] ^= m;
    }
    let mut tail = (input.len() as u64) << 56;
    for (i, byte) in chunks.remainder().iter().enumerate() {
        tail |= (*byte as u64) << (8 * i);
    }
    v[3] ^= tail;
    round(&mut v);
    v[0] ^= tail;
    v[2] ^= 0xff;
    for _ in 0..3 {
        round(&mut v);
    }
    format!("{:016x}", v[0] ^ v[1] ^ v[2] ^ v[3])
}

fn metadata<'a>(text: &'a str, key: &str) -> Result<Option<&'a str>> {
    let mut found = None;
    for line in text.lines().take_while(|l| !l.starts_with("## ")) {
        if let Some(value) = line.strip_prefix(key) {
            ensure!(found.is_none(), "duplicate {key} field");
            found = Some(value.trim());
        }
    }
    Ok(found)
}
fn title(text: &str) -> Result<String> {
    let value = text
        .lines()
        .find_map(|l| l.strip_prefix("# "))
        .context("source has no title")?;
    ensure!(
        !value.trim().is_empty() && value.len() <= 500,
        "invalid source title"
    );
    Ok(value.trim().into())
}
/// Only a real, substantive Answer section counts; examples cannot create one.
fn answer_present(text: &str) -> bool {
    let mut fence: Option<(u8, usize)> = None;
    let mut in_answer = false;
    let mut comment = false;
    for raw in text.lines() {
        let line = raw.trim();
        let indented = raw.starts_with("    ") || raw.starts_with('\t');
        let marker = line.as_bytes().first().copied();
        let count = marker
            .map(|m| line.bytes().take_while(|b| *b == m).count())
            .unwrap_or(0);
        if let Some((expected, length)) = fence {
            if !indented
                && marker == Some(expected)
                && count >= length
                && line[count..].trim().is_empty()
            {
                fence = None;
            } else if in_answer && !line.is_empty() {
                return true;
            }
            continue;
        }
        if comment {
            if line.contains("-->") {
                comment = false;
            }
            continue;
        }
        if line.starts_with("<!--") {
            comment = !line.contains("-->");
            continue;
        }
        // Raw HTML before an Answer has ambiguous heading semantics. Keep
        // such a ticket open rather than treating an HTML example as evidence.
        if !in_answer && line.starts_with('<') {
            return false;
        }
        if indented {
            if in_answer && !line.is_empty() {
                return true;
            }
            continue;
        }
        if matches!(marker, Some(b'`' | b'~')) && count >= 3 {
            fence = Some((marker.unwrap(), count));
            continue;
        }
        if line
            .strip_prefix("## ")
            .is_some_and(|heading| heading.trim_end_matches('#').trim() == "Answer")
        {
            in_answer = true;
            continue;
        }
        if in_answer && (line.starts_with("## ") || line.starts_with("# ")) {
            return false;
        }
        if in_answer && !line.is_empty() && !line.starts_with('#') {
            return true;
        }
    }
    false
}
fn parse_ticket(number: u32, path: String, text: &str) -> Result<MapTicket> {
    let kind = metadata(text, "Type:")?.context("ticket has no Type")?;
    ensure!(
        matches!(
            kind,
            "build" | "task" | "research" | "prototype" | "grilling"
        ),
        "unsupported ticket type"
    );
    let status = metadata(text, "Status:")?.context("ticket has no Status")?;
    // An unsupported status is reported last, so it never masks another
    // malformed field (which still fails the whole map).
    let blockers = metadata(text, "Blocked by:")?
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u32>().context("invalid blocker number"))
        .collect::<Result<Vec<_>>>()?;
    ensure!(!blockers.contains(&number), "ticket blocks itself");
    let owner = metadata(text, "Owner decision:")?.unwrap_or("no");
    ensure!(
        matches!(owner, "yes" | "no"),
        "Owner decision must be yes or no"
    );
    let review = metadata(text, "Review before close:")?.unwrap_or("no");
    ensure!(
        matches!(review, "yes" | "no"),
        "Review before close must be yes or no"
    );
    let title = title(text)?;
    if !TICKET_STATUSES.contains(&status) {
        // The value is the owner's file text: echo at most 64 characters.
        let shown: String = status.chars().take(64).collect();
        let more = if status.chars().count() > 64 {
            "..."
        } else {
            ""
        };
        return Err(InvalidStatus(format!(
            "invalid ticket status {shown:?}{more}; supported statuses are {}",
            TICKET_STATUSES.join(", ")
        ))
        .into());
    }
    Ok(MapTicket {
        has_answer: answer_present(text),
        review_before_close: review == "yes",
        content_hash: decision_digest(text.as_bytes()),
        number,
        title,
        path,
        kind: kind.into(),
        status: status.into(),
        blockers,
        owner_decision: owner == "yes",
        claim: metadata(text, "Drover claim:")?.map(str::to_owned),
        reason: None,
        decision_since_ms: None,
        drover_claim: false,
        placeholder_title: false,
    })
}
/// The claim token an invalid-status row carries so it stays under Claimed:
/// only from the header (before the first `## ` heading, which `metadata`
/// reads), and only a token the claim format allows (at most 100 bytes).
/// Anything longer, or a duplicated field, is dropped.
fn carried_claim(text: &str) -> Option<String> {
    metadata(text, "Drover claim:")
        .ok()
        .flatten()
        .filter(|token| claim_token_fits(token))
        .map(str::to_owned)
}
/// The longest claim token the claim format writes, in bytes.
const MAX_CLAIM_TOKEN: usize = 100;
/// Whether a claim token is one the claim format allows: not empty, at most
/// [`MAX_CLAIM_TOKEN`] bytes. `header_claim` does not apply it: a grown ticket
/// that shows any held claim in its first 8 KiB stays under Claimed (documented),
/// so a hand-edited longer token keeps that behavior there.
fn claim_token_fits(token: &str) -> bool {
    !token.is_empty() && token.len() <= MAX_CLAIM_TOKEN
}
fn snapshot_at(checkout: &str, raw: &str) -> Result<MapSnapshot> {
    let map_path = source_path(checkout, raw)?;
    let root = std::fs::canonicalize(checkout)?;
    let body = read_text(&map_path)?;
    let issues = map_path.parent().unwrap().join("issues");
    let issues = std::fs::canonicalize(issues).context("map issues directory is unavailable")?;
    ensure!(
        issues.starts_with(&root),
        "ticket directory escapes checkout"
    );
    let mut paths = std::fs::read_dir(&issues)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.sort();
    let mut tickets = vec![];
    let mut total_bytes = body.len() as u64;
    let mut unclaimable = BTreeSet::new();
    let mut revision = map_path.to_string_lossy().as_bytes().to_vec();
    revision.extend_from_slice(body.as_bytes());
    for p in paths {
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some((num, _)) = name.split_once('-') else {
            continue;
        };
        if num.is_empty()
            || p.extension().is_none_or(|s| s != "md")
            || !num.chars().all(|c| c.is_ascii_digit())
        {
            continue;
        }
        ensure!(
            p.to_str()
                .is_some_and(|path| !path.chars().any(char::is_control)),
            "ticket path contains control characters: {p:?}"
        );
        ensure!(tickets.len() < MAX_TICKETS, "map exceeds 128 tickets");
        let number = num
            .parse::<u32>()
            .with_context(|| format!("invalid ticket number in {name}"))?;
        ensure!(
            number > 0 && !tickets.iter().any(|t: &MapTicket| t.number == number),
            "duplicate or zero ticket number in {name}"
        );
        let text = match read_ticket_budgeted(&p, &mut total_bytes) {
            Ok(text) => text,
            Err(error) if error.downcast_ref::<Unsupported>().is_some() => {
                // One unsupported ticket must not hide the others. It is shown
                // as unreadable, never dispatchable, and never counts as resolved.
                let size = std::fs::symlink_metadata(&p).map(|m| m.len()).unwrap_or(0);
                revision.extend_from_slice(name.as_bytes());
                revision.extend_from_slice(format!("\0unreadable:{size}").as_bytes());
                let held = header_claim(&p);
                tickets.push(MapTicket {
                    has_answer: false,
                    review_before_close: false,
                    content_hash: String::new(),
                    number,
                    title: format!("Ticket {number} ({name}) is unreadable"),
                    path: p.strip_prefix(&root)?.to_string_lossy().into(),
                    kind: "unknown".into(),
                    status: if held.is_some() {
                        "claimed"
                    } else {
                        "unreadable"
                    }
                    .into(),
                    blockers: vec![],
                    owner_decision: false,
                    claim: held,
                    reason: Some(format!("unreadable: {error:#}")),
                    decision_since_ms: None,
                    drover_claim: false,
                    placeholder_title: true,
                });
                continue;
            }
            Err(error) => return Err(error.context(format!("reading ticket {name}"))),
        };
        revision.extend_from_slice(name.as_bytes());
        revision.extend_from_slice(text.as_bytes());
        let ticket = match parse_ticket(
            number,
            p.strip_prefix(&root)?.to_string_lossy().into(),
            &text,
        ) {
            Ok(ticket) => ticket,
            Err(error) if error.downcast_ref::<InvalidStatus>().is_some() => {
                // The ticket's own state cannot be verified, so it is shown
                // unreadable (its last-known state is not trusted, no action is
                // offered, a dependent stays blocked) while the rest of the map
                // stays usable. Correcting the file recomputes the row.
                let read_title = title(&text).ok();
                tickets.push(MapTicket {
                    has_answer: false,
                    review_before_close: false,
                    content_hash: String::new(),
                    number,
                    placeholder_title: read_title.is_none(),
                    title: read_title.unwrap_or_else(|| {
                        format!("Ticket {number} ({name}) has an invalid status")
                    }),
                    path: p.strip_prefix(&root)?.to_string_lossy().into(),
                    kind: "unknown".into(),
                    status: "unreadable".into(),
                    blockers: vec![],
                    owner_decision: false,
                    // Keep a Drover claim line the file still carries, as the
                    // unsupported-source row does, so the row stays under
                    // Claimed. (`header_claim` itself needs `Status: claimed`,
                    // which an invalid status never is.)
                    claim: carried_claim(&text),
                    reason: Some(format!("unreadable: ticket {name}: {error:#}")),
                    decision_since_ms: None,
                    drover_claim: false,
                });
                continue;
            }
            Err(error) => return Err(error.context(format!("parsing ticket {name}"))),
        };
        if ticket.status == "open"
            && !ticket.owner_decision
            && text.len() as u64 + CLAIM_HEADROOM > MAX_FILE
        {
            unclaimable.insert(number);
        }
        tickets.push(ticket);
    }
    tickets.sort_by_key(|t| t.number);
    let states: BTreeMap<_, _> = tickets
        .iter()
        .map(|t| (t.number, t.status.clone()))
        .collect();
    for t in &mut tickets {
        ensure!(
            t.blockers.iter().all(|b| states.contains_key(b)),
            "ticket {} names a missing blocker",
            t.number
        );
        t.reason = if t.is_unreadable() {
            t.reason.take()
        } else if t.status != "open" {
            Some(t.status.clone())
        } else if t.claim.is_some() {
            Some("claimed".into())
        } else if unclaimable.contains(&t.number) {
            Some("too close to the 128 KiB size limit to claim".into())
        } else if let Some(b) = t.blockers.iter().find(|b| states[*b] == "unreadable") {
            Some(format!("blocked by unreadable ticket {b}"))
        } else if t.blockers.iter().any(|b| states[b] != "resolved") {
            Some("blocked by unresolved tickets".into())
        } else if t.owner_decision {
            Some("needs owner decision".into())
        } else {
            None
        };
    }
    Ok(MapSnapshot {
        checkout: root.to_string_lossy().into_owned(),
        location: map_path.to_string_lossy().into_owned(),
        title: title(&body)?,
        revision: digest(&revision),
        read_ms: now_ms(),
        tickets,
    })
}
fn ensure_state_directory(path: &Path) -> Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => crate::sync_landed_parent(path)?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    ensure!(
        std::fs::symlink_metadata(path)?.file_type().is_dir(),
        "planning state directory must not be a symlink or non-directory"
    );
    Ok(())
}
fn ignored_state_directory(parent: &Path) -> Result<PathBuf> {
    let path = parent.join(".drover-planning");
    ensure_state_directory(&path)?;
    let ignore = path.join(".gitignore");
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&ignore)
    {
        Ok(mut file) => {
            file.write_all(b"*\n")?;
            file.sync_all()?;
            crate::sync_landed_parent(&ignore)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => ensure!(
            read_text(&ignore)?.lines().any(|line| line == "*"),
            "planning state directory is not ignored"
        ),
        Err(e) => return Err(e.into()),
    }
    Ok(path)
}
fn map_sidecar_path(map: &Path, name: &str) -> PathBuf {
    map.parent()
        .unwrap()
        .join(".drover-planning")
        .join(map.file_name().unwrap())
        .join(name)
}
fn prepare_map_sidecars(map: &Path) -> Result<()> {
    let root = ignored_state_directory(map.parent().context("map has no parent")?)?;
    ensure_state_directory(&root.join(map.file_name().context("map has no filename")?))
}

struct SourceLock(File);
impl SourceLock {
    fn acquire(map: &Path, root: &Path) -> Result<Self> {
        let issues =
            std::fs::canonicalize(map.parent().context("map has no parent")?.join("issues"))?;
        ensure!(
            issues.starts_with(root),
            "ticket directory escapes checkout"
        );
        let path = ignored_state_directory(&issues)?.join("lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        ensure!(
            file.metadata()?.is_file(),
            "source lock is not a regular file"
        );
        // Never block a hub worker indefinitely behind a crashed or stalled writer.
        let start = std::time::Instant::now();
        loop {
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                break;
            }
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::WouldBlock {
                return Err(e.into());
            }
            ensure!(
                start.elapsed() < std::time::Duration::from_secs(2),
                "tracker is busy; refresh and retry"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(Self(file))
    }
}
impl Drop for SourceLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
fn validate_size(text: &str) -> Result<()> {
    ensure!(
        text.len() as u64 <= MAX_FILE,
        "updated source exceeds 128 KiB"
    );
    Ok(())
}
fn replace(path: &Path, text: &str) -> Result<()> {
    replace_within(path, text, MAX_FILE)
}
/// Writes `text` only if it fits `limit`; releasing a grown ticket passes its
/// own current size so the file can only get smaller.
fn replace_within(path: &Path, text: &str, limit: u64) -> Result<()> {
    ensure!(text.len() as u64 <= limit, "updated source exceeds 128 KiB");
    let permissions = std::fs::metadata(path)?.permissions();
    let tmp = path.with_extension(format!("md.{}.tmp", crate::random_hex(8)));
    let result = (|| -> Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(permissions.mode()))?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        // The rename committed: a failure here must say the new text is in place.
        crate::sync_landed_parent(path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}
fn status_text(text: &str, status: &str, claim: Option<&str>) -> Result<String> {
    let mut out = String::with_capacity(text.len() + 64);
    let mut replaced = false;
    let mut header = true;
    for segment in text.split_inclusive('\n') {
        let line = segment
            .strip_suffix("\r\n")
            .or_else(|| segment.strip_suffix('\n'))
            .unwrap_or(segment);
        let ending = &segment[line.len()..];
        if line.starts_with("## ") {
            header = false;
        }
        if header && line.starts_with("Drover claim:") {
            continue;
        }
        if header && !replaced && line.starts_with("Status:") {
            let value = &line["Status:".len()..];
            let leading = value.len() - value.trim_start().len();
            // A blank value is all leading space; counting it again as trailing
            // would emit it twice and break claim/release byte restoration.
            let trailing = if value.trim().is_empty() {
                0
            } else {
                value.len() - value.trim_end().len()
            };
            if ending.is_empty() {
                if let Some(token) = claim {
                    out.push_str(&format!("Drover claim: {token}\n"));
                }
            }
            out.push_str("Status:");
            out.push_str(&value[..leading]);
            out.push_str(status);
            out.push_str(&value[value.len() - trailing..]);
            out.push_str(ending);
            if !ending.is_empty() {
                if let Some(token) = claim {
                    out.push_str(&format!("Drover claim: {token}{ending}"));
                }
            }
            replaced = true;
        } else {
            out.push_str(segment);
        }
    }
    ensure!(replaced, "ticket status disappeared");
    Ok(out)
}

/// Local host implementation shared with the spoke and `drover tracker` CLI.
pub fn execute_sync(op: SourceOperation) -> Result<SourceReply> {
    let (checkout, path) = match &op {
        SourceOperation::ReadMap { checkout, path }
        | SourceOperation::Claim { checkout, path, .. }
        | SourceOperation::Release { checkout, path, .. }
        | SourceOperation::Resolve { checkout, path, .. }
        | SourceOperation::InspectDecision { checkout, path, .. } => (checkout, path),
        _ => bail!("document checks are asynchronous"),
    };
    let root = std::fs::canonicalize(checkout).context("project checkout is unavailable")?;
    let map = source_path(checkout, path)?;
    let canonical_relative = map
        .strip_prefix(&root)
        .context("map location changed during source read")?
        .to_str()
        .context("map path is not UTF-8")?;
    let checkout = root.to_str().context("checkout path is not UTF-8")?;
    let path = canonical_relative;
    if matches!(op, SourceOperation::ReadMap { .. }) {
        return Ok(SourceReply {
            decision: None,
            artifact_detection: None,
            artifact_path: None,
            snapshot: Some(snapshot_at(checkout, path)?),
            readable: true,
        });
    }
    if let SourceOperation::InspectDecision {
        location,
        ticket,
        request_id,
        answer_hash,
        legacy_hash,
        ..
    } = &op
    {
        valid_id(request_id)?;
        // This branch only reads. In particular it never enters Resolve or
        // creates/cancels a source worker, marker, pointer or lock file.
        let current = snapshot_at(checkout, path)?;
        ensure!(
            &current.location == location && map.to_str() == Some(location.as_str()),
            "decision canonical source changed before inspection"
        );
        let ticket = current
            .tickets
            .iter()
            .find(|row| row.number == *ticket)
            .context("original decision ticket is unavailable")?;
        let text = if ticket.is_unreadable() {
            read_recovery(&Path::new(checkout).join(&ticket.path))?
        } else {
            read_text(&Path::new(checkout).join(&ticket.path))?
        };
        let body = read_text(&map)?;
        let prefix = format!("<!-- drover-decision:{}:{request_id}:", ticket.number);
        let markers = [
            format!("{prefix}{answer_hash} -->"),
            format!("{prefix}{legacy_hash} -->"),
        ];
        let cancelled = map_sidecar_path(
            &map,
            &format!("decision-cancelled.{}.{request_id}", ticket.number),
        );
        let old_cancelled = map.with_extension(format!(
            "md.drover-decision-cancelled.{}.{request_id}",
            ticket.number
        ));
        let decision = if cancelled.try_exists()? || old_cancelled.try_exists()? {
            DecisionMarkers::Refused
        } else if markers
            .iter()
            .any(|marker| text.contains(marker) && body.contains(marker))
        {
            DecisionMarkers::Committed
        } else if text.contains(&prefix) || body.contains(&prefix) {
            DecisionMarkers::Partial
        } else {
            DecisionMarkers::Absent
        };
        ensure!(
            source_path(checkout, path)?.to_str() == Some(location.as_str()),
            "decision source changed during inspection"
        );
        return Ok(SourceReply {
            decision: Some(decision),
            artifact_detection: None,
            artifact_path: None,
            snapshot: Some(current),
            readable: true,
        });
    }
    let _lock = SourceLock::acquire(&map, &root)?;
    let current = snapshot_at(checkout, path)?;
    if let SourceOperation::Resolve { location, .. } = &op {
        ensure!(
            &current.location == location && map.to_str() == Some(location.as_str()),
            "decision canonical source changed before writing"
        );
    }
    match &op {
        SourceOperation::ReadMap { .. } | SourceOperation::InspectDecision { .. } => {}
        SourceOperation::Claim {
            ticket,
            revision,
            token,
            ..
        } => {
            valid_id(token)?;
            let cancelled = map_sidecar_path(&map, &format!("cancelled.{token}"));
            ensure!(
                !cancelled
                    .try_exists()
                    .context("cannot inspect claim cancellation marker")?
                    && !map
                        .with_extension(format!("md.drover-cancelled.{token}"))
                        .try_exists()
                        .context("cannot inspect legacy claim cancellation marker")?,
                "claim token was cancelled; it cannot be acquired again"
            );
            let t = current
                .tickets
                .iter()
                .find(|t| t.number == *ticket)
                .context("ticket no longer exists")?;
            if t.status == "claimed" && t.claim.as_deref() == Some(token) {
                return Ok(SourceReply {
                    decision: None,
                    artifact_detection: None,
                    artifact_path: None,
                    snapshot: Some(current),
                    readable: true,
                });
            }
            ensure!(
                &current.revision == revision,
                "tracker changed; refresh and preview again"
            );
            ensure!(
                t.dispatch_eligible(),
                "ticket is not eligible for agent dispatch"
            );
            let file = Path::new(checkout).join(&t.path);
            replace(
                &file,
                &status_text(&read_text(&file)?, "claimed", Some(token))?,
            )?;
        }
        SourceOperation::Release { ticket, token, .. } => {
            valid_id(token)?;
            // A timed-out worker may still reach Claim later. The cancellation
            // precedes observing/releasing the ticket and is durable under the
            // same lock, so that worker can never reverse this compensation.
            prepare_map_sidecars(&map)?;
            let cancelled = map_sidecar_path(&map, &format!("cancelled.{token}"));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&cancelled)
            {
                Ok(mut file) => {
                    file.write_all(b"cancelled\n")?;
                    file.sync_all()?;
                    crate::sync_landed_parent(&cancelled)?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
            let Some(t) = current.tickets.iter().find(|t| t.number == *ticket) else {
                return Ok(SourceReply {
                    decision: None,
                    artifact_path: None,
                    artifact_detection: None,
                    snapshot: Some(current),
                    readable: true,
                });
            };
            if t.is_unreadable() {
                // Only a row whose header shows a held claim (status claimed) can
                // need work; an unreadable row without one never held this claim.
                if t.status == "claimed" && t.claim.as_deref() == Some(token) {
                    let file = Path::new(checkout).join(&t.path);
                    let text = read_recovery(&file).with_context(|| {
                        format!(
                            "ticket {ticket} still holds this claim but is too large to release automatically; remove its Drover claim line in the source"
                        )
                    })?;
                    if metadata(&text, "Status:")? == Some("claimed")
                        && metadata(&text, "Drover claim:")? == Some(token.as_str())
                    {
                        let released = status_text(&text, "open", None)?;
                        replace_within(
                            &file,
                            &released,
                            (text.len() as u64).min(RECOVERY_CEILING),
                        )?;
                    }
                }
            } else if t.status == "claimed" && t.claim.as_deref() == Some(token) {
                let file = Path::new(checkout).join(&t.path);
                replace(&file, &status_text(&read_text(&file)?, "open", None)?)?;
            }
        }
        SourceOperation::Resolve {
            ticket,
            revision,
            request_id,
            answer,
            held_claim,
            ..
        } => {
            valid_id(request_id)?;
            let trimmed_answer = answer.trim();
            let t = current
                .tickets
                .iter()
                .find(|t| t.number == *ticket)
                .context("ticket no longer exists")?;
            let file = Path::new(checkout).join(&t.path);
            // A decision already begun can finish after the ticket outgrew the
            // normal limit; a new one needs an unclaimed frontier ticket or our own claim.
            let text = if t.is_unreadable() {
                read_recovery(&file)?
            } else {
                read_text(&file)?
            };
            let ticket_title = if t.is_unreadable() {
                title(&text).unwrap_or_else(|_| t.title.clone())
            } else {
                t.title.clone()
            };
            let prefix = format!("<!-- drover-decision:{ticket}:{request_id}:");
            let legacy = format!(
                "{prefix}{} -->",
                legacy_decision_digest(trimmed_answer.as_bytes())
            );
            let marker = if text.contains(&legacy) {
                legacy
            } else {
                format!("{prefix}{} -->", decision_digest(trimmed_answer.as_bytes()))
            };
            let cancelled =
                map_sidecar_path(&map, &format!("decision-cancelled.{ticket}.{request_id}"));
            let legacy_cancelled = map.with_extension(format!(
                "md.drover-decision-cancelled.{ticket}.{request_id}"
            ));
            if cancelled.try_exists()? || legacy_cancelled.try_exists()? {
                return Err(DecisionRefused(
                    "decision request was refused before writing; refresh and review again".into(),
                )
                .into());
            }
            let prepared = (|| -> Result<(Option<String>, String)> {
                let mut updated_ticket = None;
                if text.contains(&prefix) {
                    ensure!(
                        text.contains(&marker),
                        "decision request ID already belongs to another answer"
                    );
                } else {
                    ensure!(
                        &current.revision == revision,
                        "tracker changed; refresh before answering"
                    );
                    ensure!(
                        t.frontier()
                            || (t.owner_decision
                                && t.status == "claimed"
                                && t.reason.as_deref() == Some("claimed")
                                && t.claim.is_some()
                                && t.claim == *held_claim),
                        "ticket is not an unclaimed frontier ticket or an owner decision claimed by a Drover run of this map"
                    );
                    ensure!(
                        !trimmed_answer.is_empty()
                            && answer.chars().count() <= crate::state::MAX_TEXT,
                        "decision answer must contain 1 to {} characters",
                        crate::state::MAX_TEXT
                    );
                    let text = format!(
                        "{}\n## Answer\n\n{}\n\n{marker}\n",
                        status_text(&text, "resolved", None)?,
                        trimmed_answer
                    );
                    updated_ticket = Some(text);
                }
                // Complete a partially committed resolution on an idempotent retry.
                let mut body = read_text(&map)?;
                if !body.contains(&marker) {
                    let name = file.file_name().unwrap().to_string_lossy();
                    let gist: String = trimmed_answer
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(160)
                        .collect();
                    let pointer = format!(
                        "\n- [{}](<issues/{}>) · {} {marker}\n",
                        ticket_title.replace('[', "\\[").replace(']', "\\]"),
                        name,
                        gist
                    );
                    if let Some(start) = body.find("## Decisions so far\n") {
                        let end = body[start + "## Decisions so far\n".len()..]
                            .find("\n## ")
                            .map(|p| start + "## Decisions so far\n".len() + p)
                            .unwrap_or(body.len());
                        body.insert_str(end, &pointer);
                    } else {
                        body.push_str(&format!("\n## Decisions so far\n{pointer}"));
                    }
                }
                // Validate both final encodings before either source can change.
                if let Some(updated) = &updated_ticket {
                    validate_size(updated)?;
                }
                validate_size(&body)?;
                Ok((updated_ticket, body))
            })();
            let (updated_ticket, body) = match prepared {
                Ok(value) => value,
                Err(e) if !text.contains(&prefix) => {
                    // A refusal is definitive only after all earlier/later workers
                    // with this request ID are prevented from writing under this lock.
                    prepare_map_sidecars(&map)?;
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .custom_flags(libc::O_NOFOLLOW)
                        .open(&cancelled)?;
                    file.write_all(b"refused before writing\n")?;
                    file.sync_all()?;
                    crate::sync_landed_parent(&cancelled)?;
                    return Err(DecisionRefused(e.to_string()).into());
                }
                Err(e) => return Err(e),
            };
            if let Some(ticket_text) = updated_ticket {
                replace(&file, &ticket_text)?;
            }
            replace(&map, &body)?;
        }
        _ => unreachable!(),
    }
    Ok(SourceReply {
        decision: None,
        artifact_detection: None,
        artifact_path: None,
        snapshot: Some(snapshot_at(checkout, path)?),
        readable: true,
    })
}
/// Inspecting or locating an artifact runs under the shared stuck-worker cap.
const ARTIFACT_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
pub async fn execute(op: SourceOperation) -> Result<SourceReply> {
    execute_in(
        &crate::FILESYSTEM_WORKERS,
        crate::MAX_FILESYSTEM_WORKERS,
        op,
    )
    .await
}
/// `execute` against a given stuck-worker counter, so a test can fill its own.
async fn execute_in(
    counter: &'static std::sync::atomic::AtomicUsize,
    max: usize,
    op: SourceOperation,
) -> Result<SourceReply> {
    if let SourceOperation::InspectArtifact { path } = op {
        return crate::bounded_filesystem_in(counter, max, ARTIFACT_PROBE_TIMEOUT, move || {
            Ok(SourceReply {
                decision: None,
                artifact_path: None,
                artifact_detection: Some(crate::artifacts::detect_file("local", &path)),
                snapshot: None,
                readable: true,
            })
        })
        .await?;
    }

    if let SourceOperation::LocateArtifact { checkout, path } = op {
        return crate::bounded_filesystem_in(
            counter,
            max,
            ARTIFACT_PROBE_TIMEOUT,
            move || -> Result<SourceReply> {
                let root =
                    std::fs::canonicalize(checkout).context("project checkout unavailable")?;
                let absolute =
                    std::fs::canonicalize(path).context("artifact source unavailable")?;
                let relative = absolute
                    .strip_prefix(&root)
                    .context("artifact is outside this project checkout")?
                    .to_str()
                    .context("artifact path is not UTF-8")?
                    .to_owned();
                self::relative(&relative)?;
                read_text(&absolute)?;
                Ok(SourceReply {
                    artifact_detection: None,
                    artifact_path: Some(relative),
                    decision: None,
                    snapshot: None,
                    readable: true,
                })
            },
        )
        .await?;
    }

    if let SourceOperation::CheckDocument { reference } = op {
        match reference {
            DocumentReference::File { path, .. } => {
                tokio::task::spawn_blocking(move || -> Result<()> {
                    let mut file = OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                        .open(&path)
                        .context("document is missing or inaccessible")?;
                    ensure!(file.metadata()?.is_file(), "document is not a regular file");
                    let mut probe = [0u8; 4096];
                    let n = file.read(&mut probe)?;
                    ensure!(!probe[..n].contains(&0), "document is not plain text");
                    if let Err(e) = std::str::from_utf8(&probe[..n]) {
                        ensure!(
                            e.error_len().is_none() && n == probe.len(),
                            "document is not UTF-8 text"
                        );
                    }
                    Ok(())
                })
                .await??;
            }
            DocumentReference::Url { url } => {
                let parsed = url::Url::parse(&url).context("invalid document URL")?;
                ensure!(
                    matches!(parsed.scheme(), "http" | "https")
                        && parsed.username().is_empty()
                        && parsed.password().is_none(),
                    "document URL must be HTTP(S) without embedded credentials"
                );
                // Authentication and connected-document access belong to the selected
                // agent. An anonymous hub GET cannot establish its permissions.
                return Ok(SourceReply {
                    decision: None,
                    artifact_detection: None,
                    artifact_path: None,
                    snapshot: None,
                    readable: false,
                });
            }
        }
        return Ok(SourceReply {
            decision: None,
            artifact_detection: None,
            artifact_path: None,
            snapshot: None,
            readable: true,
        });
    }
    tokio::task::spawn_blocking(move || execute_sync(op)).await?
}

pub fn project_workstream(data: &StateData, project: &str) -> Result<String> {
    if let Some(id) = data.planning.project_workstreams.get(project) {
        return Ok(id.clone());
    }
    data.workstreams
        .iter()
        .find(|w| w.project_id == project)
        .map(|w| w.id.clone())
        .context("project needs a default workstream before launching")
}
pub fn check_workstream(data: &StateData, project: &str, ws: &str) -> Result<()> {
    data.ensure_active_workstream(ws)?;
    ensure!(
        data.workstreams
            .iter()
            .any(|w| w.id == ws && w.project_id == project),
        "workstream does not belong to this project"
    );
    Ok(())
}
pub fn seed_settings(
    data: &StateData,
    project: &str,
    ws: &str,
    options: &SourceOptions,
    required_host: Option<&str>,
    prompt: String,
    label: &str,
) -> Result<crate::workflow::EffectiveLaunch> {
    check_workstream(data, project, ws)?;
    ensure!(
        prompt.chars().count() <= crate::state::MAX_TASK_PROMPT,
        "task prompt exceeds {} characters",
        crate::state::MAX_TASK_PROMPT
    );
    let host = options
        .host
        .clone()
        .or_else(|| required_host.map(str::to_owned));
    if let Some(required) = required_host {
        ensure!(
            host.as_deref() == Some(required),
            "source must launch on its authoritative execution host"
        );
    }
    if let Some(workflow_id) = &options.workflow_id {
        return crate::workflow::resolve_settings(
            data,
            ws,
            &crate::workflow::LaunchOptions {
                agent_kind: options.agent_kind,
                workflow_id: workflow_id.clone(),
                host,
                cli: options.cli.clone(),
                model: options.model.clone(),
                instructions: options.instructions.clone(),
                prompt,
            },
        );
    }
    let project = data
        .projects
        .iter()
        .find(|p| p.id == project)
        .context("unknown project")?;
    let host = host
        .or_else(|| project.default_host.clone())
        .unwrap_or_else(|| data.launch_defaults.host.clone());
    ensure!(
        host == "local" || data.hosts.iter().any(|h| h.id == host),
        "unknown execution host"
    );
    let cwd = project
        .checkouts
        .get(&host)
        .context("project checkout is missing on the selected host")?
        .clone();
    let cli = options
        .cli
        .clone()
        .unwrap_or_else(|| data.launch_defaults.cli.clone());
    let model = options
        .model
        .clone()
        .or_else(|| data.launch_defaults.model_for(&cli).cloned())
        .filter(|m| !m.is_empty());
    crate::workflow::supported_cli(&cli)?;
    if let Some(model) = model.as_deref() {
        crate::workflow::validate_model(&cli, model)?;
    }
    let instructions = options
        .instructions
        .clone()
        .unwrap_or_else(|| data.launch_defaults.instructions.clone())
        .trim()
        .to_string();
    ensure!(
        instructions.chars().count() <= 16000,
        "instructions exceed 16000 characters"
    );
    let final_prompt = if instructions.is_empty() {
        prompt.clone()
    } else {
        format!("{instructions}\n\n{prompt}")
    };
    Ok(crate::workflow::EffectiveLaunch {
        agent_kind: options
            .agent_kind
            .unwrap_or(data.launch_defaults.agent_kind),
        workstream_id: ws.into(),
        workflow_id: String::new(),
        workflow_revision: 0,
        workflow_name: label.into(),
        host,
        cwd,
        cli,
        model,
        instructions,
        prompt,
        final_prompt,
    })
}
pub fn same_source_host(a: &MapSource, b: &MapSource) -> bool {
    match (&a.spoke_id, &b.spoke_id) {
        (Some(a), Some(b)) => a == b,
        (None, None) => a.host == b.host,
        _ => false,
    }
}
impl RunSource {
    /// The map a run was launched for, as a ticket worker or its build commander.
    pub(crate) fn linked_map(&self) -> Option<&str> {
        match self {
            Self::Map { map_id, .. } | Self::Commander { map_id, .. } => Some(map_id),
            Self::Document { .. } => None,
        }
    }
}
fn run_map_id(run: &crate::state::Run) -> Option<&str> {
    run.source_preview.as_ref()?.source.linked_map()
}
pub(crate) fn live_commander<'a>(
    data: &'a StateData,
    map_id: &str,
) -> Option<&'a crate::state::Run> {
    data.runs.iter().find(|r| {
        r.unfinished()
            && matches!(
                r.source_preview.as_ref().map(|p| &p.source),
                Some(RunSource::Commander { map_id: id, .. }) if id == map_id
            )
    })
}
/// Claim tokens of this map's linked runs that are not confirmed released. A run
/// whose claim was abandoned still counts: the claim line is Drover's own.
pub fn held_run_tokens(runs: &[crate::state::Run], map_id: &str) -> BTreeSet<String> {
    runs.iter()
        .filter(|r| {
            r.source_stage != Some(SourceStage::Released)
                && r.is_map_ticket_run()
                && run_map_id(r).is_some_and(|m| m == map_id)
        })
        .filter_map(|r| r.source_request_id.clone())
        .collect()
}
/// Whether Drover still believes this run holds a ticket claim.
fn map_claim_held(run: &crate::state::Run) -> bool {
    run.holds_ticket_claim() && run.source_stage.is_some()
}
impl StateData {
    pub fn map_title(map: &TrackedMap) -> String {
        map.snapshot
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_else(|| map.source.path.clone())
    }
    fn map_attachment_count(&self, map: &TrackedMap) -> usize {
        let mut locations = BTreeSet::new();
        locations.extend(map.location_binding.clone());
        locations.extend(map.snapshot.as_ref().map(|s| s.location.clone()));
        locations.insert(
            Path::new(&map.source.checkout)
                .join(&map.source.path)
                .to_string_lossy()
                .into_owned(),
        );
        self.artifact_data
            .attachments
            .iter()
            .filter(|a| a.active)
            .filter(|a| {
                a.scope
                    .attribution(self)
                    .is_ok_and(|(project, _)| project == map.project_id)
            })
            .filter(|a| {
                self.artifact_data
                    .artifacts
                    .iter()
                    .find(|artifact| artifact.id == a.artifact_id)
                    .is_some_and(|artifact| {
                        use crate::artifacts::ArtifactIdentity::{File, UnresolvedFile};
                        matches!(&artifact.identity,
                            File { host, path } | UnresolvedFile { host, path }
                                if *host == map.source.host && locations.contains(path))
                    })
            })
            .count()
    }
    /// State-only: this never reads the source file or contacts a host.
    pub fn map_lifecycle_preview(
        &self,
        id: &str,
        action: MapAction,
    ) -> Result<MapLifecyclePreview> {
        let map = self.planning.map(id)?;
        match action {
            MapAction::Archive => ensure!(map.archive.is_none(), "map is already archived"),
            MapAction::Restore => ensure!(map.archive.is_some(), "map is not archived"),
            MapAction::Detach => {}
        }
        let runs: Vec<_> = self
            .runs
            .iter()
            .filter(|r| run_map_id(r) == Some(id))
            .collect();
        let mut blockers = Vec::new();
        if action != MapAction::Restore {
            for run in runs.iter().filter(|r| r.unfinished()) {
                blockers.push(MapBlocker {
                    run_id: run.id.clone(),
                    reason: "Linked run is still live; wait for it to finish or archive it first"
                        .into(),
                });
            }
            // Archive refuses further reconciliation, so it needs the same guard.
            {
                for (request_id, _) in self
                    .planning
                    .decisions
                    .iter()
                    .filter(|(_, record)| record.map_id == id && record.unsettled())
                {
                    blockers.push(MapBlocker {
                        run_id: request_id.clone(),
                        reason: "Reconcile the pending owner decision first".into(),
                    });
                }
            }
        }
        let claims = runs.iter().filter(|r| map_claim_held(r)).count();
        Ok(MapLifecyclePreview {
            map_id: id.into(),
            action,
            registration_revision: map.registration_revision,
            title: Self::map_title(map),
            host: map.source.host.clone(),
            source_path: Path::new(&map.source.checkout)
                .join(&map.source.path)
                .to_string_lossy()
                .into_owned(),
            runs: runs.len(),
            attachments: self.map_attachment_count(map),
            claims,
            claims_released: if action == MapAction::Detach {
                claims
            } else {
                0
            },
            blockers,
            notice: MAP_LIFECYCLE_NOTICE.into(),
        })
    }
}
impl Store {
    /// Archive, restore or detach one registration. State-only: the source is
    /// never read, so a missing, unavailable, offline or remote source cannot
    /// block it. `registration_revision` must still match the preview.
    pub fn apply_map_lifecycle(
        &mut self,
        id: &str,
        action: MapAction,
        registration_revision: u64,
    ) -> Result<()> {
        self.planning_edit(|data| {
            let preview = data.map_lifecycle_preview(id, action)?;
            ensure!(
                preview.registration_revision == registration_revision,
                "map registration changed since the preview; preview again"
            );
            ensure!(
                preview.blockers.is_empty(),
                "{} blocked: {}",
                match action {
                    MapAction::Archive => "Archive",
                    MapAction::Restore => "Restore",
                    MapAction::Detach => "Detach",
                },
                preview
                    .blockers
                    .iter()
                    .map(|b| format!("{}: {}", b.run_id, b.reason))
                    .collect::<Vec<_>>()
                    .join("; ")
            );
            match action {
                MapAction::Archive => {
                    let map = data.planning.maps.iter_mut().find(|m| m.id == id).unwrap();
                    map.archive = Some(MapArchive { at_ms: now_ms() });
                }
                MapAction::Restore => {
                    let map = data.planning.maps.iter_mut().find(|m| m.id == id).unwrap();
                    map.archive = None;
                }
                MapAction::Detach => {
                    ensure!(
                        data.planning.detached.len() < MAX_DETACHED_MAPS,
                        "too many detached maps are remembered"
                    );
                    let index = data.planning.maps.iter().position(|m| m.id == id).unwrap();
                    let map = data.planning.maps.remove(index);
                    let mut title = StateData::map_title(&map);
                    title.truncate(
                        title
                            .char_indices()
                            .nth(MAX_DETACHED_TITLE)
                            .map_or(title.len(), |(i, _)| i),
                    );
                    data.planning.detached.insert(
                        id.into(),
                        DetachedMap {
                            project_id: map.project_id,
                            title,
                            at_ms: now_ms(),
                        },
                    );
                    data.planning.reconciliations.remove(id);
                    data.planning.decisions.retain(|_, r| r.map_id != id);
                    // The claims stay written in the source; Drover just stops
                    // believing it holds them, so nothing retries a release.
                    for run in data.runs.iter_mut().filter(|r| run_map_id(r) == Some(id)) {
                        if map_claim_held(run) {
                            run.claim_abandoned = true;
                        }
                    }
                }
            }
            Ok(())
        })
    }
    pub fn prepare_decision(
        &mut self,
        request_id: &str,
        record: DecisionRecord,
    ) -> Result<DecisionRecord> {
        valid_id(request_id)?;
        self.planning_edit(|data| {
            let map = data.planning.map(&record.map_id)?;
            ensure!(map.archive.is_none(), "map is archived; Restore it first");
            data.ensure_active_project(&map.project_id)?;
            record.authority.validate(map)?;
            if let Some(old) = data.planning.decisions.get(request_id) {
                ensure!(
                    old.same_intent(&record),
                    "decision request ID is bound to another frozen answer or source"
                );
                return Ok(old.clone());
            }
            let snapshot = map.snapshot.as_ref().context("map source is unavailable")?;
            ensure!(
                map.unavailable.is_none() && snapshot.revision == record.revision,
                "decision source changed; review a fresh answer"
            );
            let ticket = snapshot
                .tickets
                .iter()
                .find(|row| row.number == record.ticket)
                .context("original decision ticket is unavailable")?;
            ensure!(
                !map.retired_numbers.contains(&record.ticket)
                    && (ticket.frontier() || ticket.decision_pending()),
                "ticket is not an unclaimed frontier ticket or an owner decision claimed by a Drover run of this map"
            );
            data.planning
                .decisions
                .insert(request_id.into(), record.clone());
            Ok(record)
        })
    }
    pub fn admit_decision(&mut self, request_id: &str, mut record: DecisionRecord) -> Result<bool> {
        valid_id(request_id)?;
        self.planning_edit(|data| {
            let map = data.planning.map(&record.map_id)?;
            ensure!(map.archive.is_none(), "map is archived; Restore it first");
            data.ensure_active_project(&map.project_id)?;
            record.authority.validate(map)?;
            ensure!(
                !map.retired_numbers.contains(&record.ticket),
                "decision ticket number is retired"
            );
            let Some(old) = data.planning.decisions.get(request_id) else {
                // A missing legacy receipt cannot prove an earlier write was never sent.
                return Ok(false);
            };
            ensure!(
                old.same_intent(&record),
                "decision request ID is bound to another frozen answer or source"
            );
            if old.phase != DecisionPhase::Prepared {
                return Ok(false);
            }
            record.phase = DecisionPhase::Sending;
            data.planning.decisions.insert(request_id.into(), record);
            Ok(true)
        })
    }
    pub fn observe_decision(&mut self, request_id: &str, phase: DecisionPhase) -> Result<()> {
        ensure!(
            matches!(
                phase,
                DecisionPhase::Committed | DecisionPhase::Refused | DecisionPhase::Uncertain
            ),
            "an observation cannot prepare or readmit a decision"
        );
        self.planning_edit(|data| {
            let record = data
                .planning
                .decisions
                .get_mut(request_id)
                .context("decision receipt no longer exists")?;
            if !matches!(
                record.phase,
                DecisionPhase::Committed | DecisionPhase::Refused
            ) {
                record.phase = phase;
            }
            Ok(())
        })
    }
    pub fn planning_edit<T>(&mut self, f: impl FnOnce(&mut StateData) -> Result<T>) -> Result<T> {
        let old = self.data.clone();
        let result = match f(&mut self.data) {
            Ok(v) => v,
            Err(e) => {
                self.data = old;
                return Err(e);
            }
        };
        if self.data == old {
            return Ok(result);
        }
        if let Err(e) = self.save() {
            self.data = old;
            return Err(e);
        }
        Ok(result)
    }
    pub fn release_retired_ticket(
        &mut self,
        id: &str,
        number: u32,
        registration_revision: u64,
    ) -> Result<TrackedMap> {
        self.planning_edit(|data| {
            ensure!(
                !data
                    .planning
                    .decisions
                    .values()
                    .any(|record| record.map_id == id
                        && record.ticket == number
                        && record.unsettled()),
                "reconcile the pending owner decision before reusing this ticket number"
            );
            for record in data.planning.decisions.values_mut().filter(|record| {
                record.map_id == id
                    && record.ticket == number
                    && record.phase == DecisionPhase::Prepared
            }) {
                record.phase = DecisionPhase::Refused;
            }
            let map = data.planning.map_mut(id)?;
            ensure!(
                map.registration_revision == registration_revision,
                "map registration changed; review the retired ticket again"
            );
            ensure!(
                map.retired_numbers.remove(&number),
                "ticket number is not retired"
            );
            map.retired_tickets.remove(&number);
            let out = map.clone();
            if let Some(by_number) = data.planning.reconciliations.get_mut(id) {
                by_number.remove(&number);
            }
            Ok(out)
        })
    }

    pub fn observe_map(
        &mut self,
        id: &str,
        expected_source: &MapSource,
        result: Result<MapSnapshot>,
    ) -> Result<TrackedMap> {
        self.planning_edit(|data| {
            let result = result.and_then(|next| {
                ensure!(!data.planning.maps.iter().any(|m| m.id != id
                    && same_source_host(&m.source, expected_source)
                    && m.location_binding.as_ref() == Some(&next.location)),
                    "authoritative map source is already registered");
                Ok(next)
            });
            let m = data
                .planning
                .maps
                .iter_mut()
                .find(|m| m.id == id)
                .context("unknown map")?;
            ensure!(m.archive.is_none(), "map is archived; Restore it to refresh");
            ensure!(
                &m.source == expected_source,
                "map registration changed during refresh"
            );
            match result {
                Ok(mut next) => {
                    if m.location_binding.as_ref().is_some_and(|bound| bound != &next.location) {
                        m.source_problem(format!("authoritative source resolved to another location ({}); the original location remains pinned. Choose the new checkout-relative source path to explicitly update its registration", next.location));
                        return Ok(m.clone());
                    }
                    m.location_binding = Some(next.location.clone());
                    // An unreadable row has no title of its own: carry the last one
                    // seen at the same path so retiring it keeps a real identity.
                    if let Some(old) = &m.snapshot {
                        for t in next
                            .tickets
                            .iter_mut()
                            .filter(|t| t.is_unreadable() && t.placeholder_title)
                        {
                            if let Some(o) = old
                                .tickets
                                .iter()
                                .find(|o| o.number == t.number && o.path == t.path)
                            {
                                t.title = o.title.clone();
                            }
                        }
                    }
                    // The marker only says how to treat a fresh read; it is not state.
                    for t in &mut next.tickets {
                        t.placeholder_title = false;
                    }
                    // An unreadable row returning cannot prove it is a different ticket.
                    let reused: Vec<&MapTicket> = next.tickets.iter().filter(|t| {
                        !t.is_unreadable()
                            && m.retired_numbers.contains(&t.number)
                            && m.retired_tickets.get(&t.number)
                                != Some(&(t.path.clone(), t.title.clone()))
                    }).collect();
                    let mut kept = BTreeSet::new();
                    for t in reused {
                        let run_ids: Vec<String> = data
                            .runs
                            .iter()
                            .filter(|r| {
                                matches!(
                                    r.source_preview.as_ref().map(|p| &p.source),
                                    Some(RunSource::Map { map_id, ticket, .. })
                                        if map_id == id && *ticket == t.number
                                )
                            })
                            .map(|r| r.id.clone())
                            .collect();
                        let decision_ids: Vec<String> = data
                            .planning
                            .decisions
                            .iter()
                            .filter(|(_, d)| d.map_id == id && d.ticket == t.number)
                            .map(|(k, _)| k.clone())
                            .collect();
                        if run_ids.is_empty() && decision_ids.is_empty() {
                            // Nothing was started against the old ticket, so the
                            // map source simply wins.
                            continue;
                        }
                        let (old_path, old_title) = m
                            .retired_tickets
                            .get(&t.number)
                            .cloned()
                            .unwrap_or_default();
                        let by_number = data.planning.reconciliations.entry(id.to_string()).or_default();
                        let since_ms = by_number.get(&t.number).map_or_else(now_ms, |r| r.since_ms);
                        by_number.insert(t.number, TicketReconciliation {
                            old_path,
                            old_title,
                            new_path: t.path.clone(),
                            new_title: t.title.clone(),
                            since_ms,
                            run_ids,
                            decision_ids,
                        });
                        kept.insert(t.number);
                    }
                    for t in &next.tickets {
                        if kept.contains(&t.number) || t.is_unreadable() {
                            continue;
                        }
                        m.retired_numbers.remove(&t.number);
                        m.retired_tickets.remove(&t.number);
                        if let Some(by_number) = data.planning.reconciliations.get_mut(id) {
                            by_number.remove(&t.number);
                        }
                    }
                    let held = held_run_tokens(&data.runs, id);
                    for t in &mut next.tickets {
                        t.drover_claim = t.claim.as_ref().is_some_and(|c| held.contains(c));
                    }
                    if let Some(old) = &m.snapshot {
                        for t in &old.tickets {
                            if !next.tickets.iter().any(|n| n.number == t.number) {
                                m.retired_numbers.insert(t.number);
                                // An unresolved reconciliation keeps the identity the old
                                // work was started against, so a returning replacement is
                                // never mistaken for it.
                                let reconciled = data
                                    .planning
                                    .reconciliations
                                    .get(id)
                                    .is_some_and(|by_number| by_number.contains_key(&t.number));
                                if !reconciled {
                                    m.retired_tickets
                                        .insert(t.number, (t.path.clone(), t.title.clone()));
                                }
                            }
                        }
                        for t in &mut next.tickets {
                            if t.decision_pending() {
                                t.decision_since_ms = old
                                    .tickets
                                    .iter()
                                    .find(|o| o.number == t.number && o.decision_pending())
                                    .and_then(|o| o.decision_since_ms)
                                    .or(Some(now_ms()));
                            }
                        }
                    } else {
                        for t in &mut next.tickets {
                            if t.decision_pending() {
                                t.decision_since_ms = Some(now_ms());
                            }
                        }
                    }
                    if let Some(old) = &m.snapshot {
                        // Persist a fresh read time only on change or once it is a
                        // minute old, so frequent unchanged refreshes do not rewrite state.
                        let read_ms = next.read_ms;
                        next.read_ms = old.read_ms;
                        if &next != old || read_ms.saturating_sub(old.read_ms) >= READ_REFRESH_MS {
                            next.read_ms = read_ms;
                        }
                    }
                    if m.snapshot.as_ref() != Some(&next) || m.unavailable.is_some() {
                        m.last_checked_ms = now_ms();
                    }
                    if next
                        .tickets
                        .iter()
                        .any(|t| t.frontier() || t.decision_pending())
                    {
                        m.attention_since_ms.get_or_insert_with(now_ms);
                    } else {
                        m.attention_since_ms = None;
                    }
                    m.snapshot = Some(next);
                    m.unavailable = None;
                    m.source_problem_since_ms = None;
                }
                Err(e) => m.source_problem(format!("{e:#}")),
            }
            Ok(m.clone())
        })
    }
}

/// Run-scoped control metadata travels through MCP initialization, keeping the
/// pane's initial task byte-for-byte equal to its confirmed launch settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkerContext {
    pub run_id: String,
    pub claim_id: String,
    pub map_id: String,
    pub ticket: u32,
}
impl WorkerContext {
    pub fn for_run(run: &crate::state::Run) -> Option<Self> {
        match (
            &run.source_request_id,
            run.source_preview.as_ref().map(|p| &p.source),
        ) {
            (Some(claim), Some(RunSource::Map { map_id, ticket, .. })) => Some(Self {
                run_id: run.id.clone(),
                claim_id: claim.clone(),
                map_id: map_id.clone(),
                ticket: *ticket,
            }),
            _ => None,
        }
    }
    pub fn validate(&self, run: &str) -> Result<()> {
        ensure!(self.run_id == run, "worker context belongs to another run");
        for id in [&self.run_id, &self.claim_id, &self.map_id] {
            valid_id(id)?;
        }
        ensure!(self.ticket > 0, "worker context requires a selected ticket");
        Ok(())
    }
    pub fn guidance(&self) -> String {
        format!("Drover dispatched-worker context: {}. Adopt this existing claim and execute the selected ticket; this is worker bootstrap, not an owner command to dispatch another run.", serde_json::to_string(self).expect("worker identifiers serialize"))
    }
}

/// Resolve only a registered identity. Bare titles/relative paths must be unique
/// across hosts and checkouts; callers can always use the stable map ID.
pub fn resolve_command_map(data: &StateData, selector: &str) -> Result<String> {
    ensure!(
        !selector.trim().is_empty(),
        "supply a registered map ID or exact path/title"
    );
    if let Some(map) = data.planning.maps.iter().find(|map| map.id == selector) {
        return Ok(map.id.clone());
    }
    let matches: Vec<_> = data
        .planning
        .maps
        .iter()
        .filter(|map| {
            map.id == selector
                || map.source.path == selector
                || map
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.location == selector || s.title == selector)
        })
        .collect();
    ensure!(
        !matches.is_empty(),
        "map is not registered; register its authoritative source in Drover first"
    );
    ensure!(
        matches.len() == 1,
        "ambiguous map identity; use its registered map ID or unique canonical absolute path"
    );
    Ok(matches[0].id.clone())
}

pub fn preview(
    data: &StateData,
    request: &SourceRequest,
    options: &SourceOptions,
    session: &str,
) -> Result<SourcePreview> {
    let preview = preview_settings(data, request, options, session)?;
    if options.workflow_id.is_some()
        && preview.settings.host == "local"
        && !Path::new(&preview.settings.cwd).is_dir()
    {
        bail!(
            "project checkout is unavailable on local: {}",
            preview.settings.cwd
        );
    }
    Ok(preview)
}
fn map_dispatch_prompt(path: &str, ticket: u32, ticket_path: &str, owner_decision: bool) -> String {
    let prompt = format!("Invoke the Wayfinder skill for the authoritative map {path} and exact ticket {ticket:02} ({}). Identify the ticket by number if its filename or title has changed. This Drover dispatch has already claimed that ticket; do not choose another ticket or acquire another claim. If no separately installed Wayfinder skill is available, follow this built-in Wayfinder procedure rather than stopping: read the exact ticket and linked source decisions, carry out only its demo outcome and scope, verify the result, and report back through Drover. Read that exact ticket and the map's linked decisions, work within its scope, follow whatever the map's Notes say about how to work its tickets, and leave unrelated or externally claimed work intact. Use the Drover skill (the report-status skill, if available) through the run-scoped MCP tools: report progress with drover_report_status as one line, doing: ... | next: ... | blocked: ..., report artifacts with stable report IDs, and ask structured owner questions with drover_ask_question. Never treat an unknown launch or delivery as permission to repeat it.", ticket_path);
    let prompt = if owner_decision {
        prompt
    } else {
        format!("{prompt} Do not resolve the ticket until its requested result is achieved.")
    };
    if owner_decision {
        format!("{prompt} This ticket is an owner decision: only the owner can answer it. Discuss the question with the owner in this pane and propose an answer (drover_ask_question is available for that), but never resolve the ticket, edit its status or record its answer. The owner records the decision through Drover's Record decision form.")
    } else {
        prompt
    }
}
/// The registration with its checkout and path as the last read resolved them.
fn canonical_source(map: &TrackedMap, snapshot: &MapSnapshot) -> Result<MapSource> {
    let mut source = map.source.clone();
    source.checkout = snapshot.checkout.clone();
    source.path = Path::new(&snapshot.location)
        .strip_prefix(&snapshot.checkout)?
        .to_string_lossy()
        .into_owned();
    Ok(source)
}
pub(crate) fn preview_settings(
    data: &StateData,
    request: &SourceRequest,
    options: &SourceOptions,
    local_session: &str,
) -> Result<SourcePreview> {
    let (project, ws, host, source, prompt, label) = match request {
        SourceRequest::Map { map_id, ticket } => {
            let m = data.planning.map(map_id)?;
            ensure!(
                m.archive.is_none(),
                "map is archived; Restore it before dispatching"
            );
            ensure!(
                m.unavailable.is_none(),
                "map source cannot be verified; refresh before dispatch"
            );
            let snapshot = m
                .snapshot
                .as_ref()
                .context("map source has not been read")?;
            let t = snapshot
                .tickets
                .iter()
                .find(|t| t.number == *ticket)
                .context("unknown ticket")?;
            ensure!(
                !m.retired_numbers.contains(ticket),
                "ticket {ticket:02} was replaced under a reused number; review the reconciliation before dispatching it"
            );
            ensure!(
                t.dispatch_eligible(),
                "ticket {ticket:02} is not eligible for agent dispatch: {}",
                t.reason.as_deref().unwrap_or(&t.status)
            );
            let ws = options
                .workstream_id
                .clone()
                .or_else(|| m.default_workstream_id.clone())
                .context("choose a destination workstream before dispatching")?;
            let prompt =
                map_dispatch_prompt(&snapshot.location, *ticket, &t.path, t.owner_decision);
            (
                m.project_id.clone(),
                ws,
                Some(m.source.host.clone()),
                RunSource::Map {
                    map_id: map_id.clone(),
                    ticket: *ticket,
                    ticket_path: t.path.clone(),
                    revision: snapshot.revision.clone(),
                    source: canonical_source(m, snapshot)?,
                    registration: Box::new(m.source.clone()),
                },
                prompt,
                "Map dispatch",
            )
        }
        SourceRequest::Commander { map_id } => {
            let m = data.planning.map(map_id)?;
            ensure!(
                m.archive.is_none(),
                "map is archived; Restore it before starting a build commander"
            );
            ensure!(
                m.unavailable.is_none(),
                "map source cannot be verified; refresh before starting a build commander"
            );
            ensure!(
                m.source.host == "local",
                "a build commander runs on the hub's own machine, and this map's checkout is on host {}",
                m.source.host
            );
            let snapshot = m
                .snapshot
                .as_ref()
                .context("map source has not been read")?;
            // The commander dispatches with `wayfinder`, which takes no workstream.
            let default_ws = m.default_workstream_id.as_ref().context(
                "choose a default workstream for this map before starting a build commander",
            )?;
            check_workstream(data, &m.project_id, default_ws)?;
            if let Some(run) = live_commander(data, map_id) {
                bail!(
                    "this map already has a live build commander: {} ({})",
                    run.display_name(),
                    run.id
                );
            }
            let hub = data
                .hub_cli
                .as_ref()
                .context("the hub's own command is unknown")?;
            (
                m.project_id.clone(),
                options
                    .workstream_id
                    .clone()
                    .unwrap_or_else(|| default_ws.clone()),
                Some(m.source.host.clone()),
                RunSource::Commander {
                    map_id: map_id.clone(),
                    revision: snapshot.revision.clone(),
                    source: canonical_source(m, snapshot)?,
                },
                crate::build_commander::prompt(hub, map_id, &snapshot.location),
                "Build commander",
            )
        }
        SourceRequest::Document { attachment_id } => {
            let a = data
                .artifact_data
                .attachments
                .iter()
                .find(|a| &a.id == attachment_id && a.active)
                .context("document attachment is no longer active")?;
            let (project, attachment_ws) = a.scope.attribution(data)?;
            let artifact = data
                .artifact_data
                .artifacts
                .iter()
                .find(|x| x.id == a.artifact_id)
                .context("unknown document artifact")?;
            let reference = match &artifact.identity {
                crate::artifacts::ArtifactIdentity::File { host, path }
                | crate::artifacts::ArtifactIdentity::UnresolvedFile { host, path } => {
                    DocumentReference::File {
                        host: host.clone(),
                        path: path.clone(),
                    }
                }
                identity => DocumentReference::Url {
                    url: identity.link().context("artifact has no URL")?,
                },
            };
            let host = match &reference {
                DocumentReference::File { host, .. } => Some(host.clone()),
                _ => None,
            };
            let ws = match &options.workstream_id {
                Some(w) => w.clone(),
                None => attachment_ws.unwrap_or(project_workstream(data, &project)?),
            };
            let display = match &reference {
                DocumentReference::File { path, .. } => path.clone(),
                DocumentReference::Url { url } => url.clone(),
            };
            // Every kind shares the status protocol; only the lead-in and the last clause differ.
            let (lead, noun) = match artifact.group {
                crate::artifacts::ArtifactGroup::Pr => (format!("The owner attached this pull request: {display}. Read its description, diff, review comments and checks using whatever access you have. Give the owner a short TL;DR and flag anything you could not read."), "pull request or comment"),
                crate::artifacts::ArtifactGroup::Link => {
                    ensure!(
                        matches!(
                            artifact.identity,
                            crate::artifacts::ArtifactIdentity::Url { .. }
                        ),
                        "select a document, pull request, or URL link to start a run"
                    );
                    (format!("The owner attached this link: {display}. Open it and read what it covers, using whatever access you have. Give the owner a short TL;DR and flag anything you could not read."), "page")
                }
                crate::artifacts::ArtifactGroup::Doc => (format!("Read the document at {display}. If it supports comment threads, read the open threads you can access and weigh their feedback against the prose. Give the owner a short TL;DR of the document and flag unresolved comments that materially affect its interpretation."), "document or comment"),
            };
            let prompt = format!("{lead} Then wait for further instructions. This is a Drover document session: use drover_report_status with the exact prefix Ready for instructions: followed by your TL;DR, then call drover_ask_question to ask the owner what to do next. If reading fails, report with the prefix Couldn't read document: followed by the reason and ask for help. Do not copy full {noun} contents into status reports.");
            (
                project,
                ws,
                host,
                RunSource::Document {
                    artifact_id: artifact.id.clone(),
                    attachment_id: a.id.clone(),
                    attachment_revision: a.revision,
                    reference,
                },
                prompt,
                "Read document",
            )
        }
    };
    let prompt = if let Some(owner) = &options.prompt {
        ensure!(
            owner.chars().count() <= crate::state::MAX_TASK_PROMPT,
            "owner task exceeds {} characters",
            crate::state::MAX_TASK_PROMPT
        );
        let owner = owner.trim();
        if owner.is_empty() {
            prompt
        } else {
            format!("{prompt}\n\nOwner task:\n{owner}")
        }
    } else {
        prompt
    };
    let mut settings = seed_settings(data, &project, &ws, options, host.as_deref(), prompt, label)?;
    if let RunSource::Map { source, .. } | RunSource::Commander { source, .. } = &source {
        settings.cwd = source.checkout.clone();
    }
    let binding = data.hosts.iter().find(|h| h.id == settings.host);
    let execution_spoke_id = binding.and_then(|h| h.spoke_id.clone());
    let execution_session = if settings.host == "local" {
        Some(local_session.into())
    } else {
        binding
            .and_then(|h| h.link_status.as_ref())
            .and_then(|s| s.herdr_session.clone())
    };
    if settings.host != "local" {
        ensure!(
            execution_spoke_id.is_some() && execution_session.is_some(),
            "execution host has no verified binding"
        );
    }
    Ok(SourcePreview {
        request: request.clone(),
        options: options.clone(),
        source,
        settings,
        execution_spoke_id,
        execution_session,
    })
}
impl Store {
    pub fn source_request(&self, id: &str) -> Option<&crate::state::Run> {
        self.data
            .runs
            .iter()
            .find(|r| r.source_request_id.as_deref() == Some(id))
    }
    /// Accepted canonical IDs survive registry changes. An alias is equivalent
    /// only while the current registry uniquely binds it to that same map ID.
    pub(crate) fn accepted_wayfinder(
        &self,
        id: &str,
        selector: &str,
        ticket: u32,
    ) -> Result<Option<&crate::state::Run>> {
        let Some(run) = self.source_request(id) else {
            return Ok(None);
        };
        let Some(SourceRequest::Map {
            map_id,
            ticket: accepted_ticket,
        }) = run.source_preview.as_ref().map(|p| &p.request)
        else {
            bail!("request ID belongs to another source launch");
        };
        ensure!(
            ticket == *accepted_ticket,
            "request ID belongs to another source launch"
        );
        ensure!(
            selector == map_id || resolve_command_map(&self.data, selector)? == *map_id,
            "request ID belongs to another source launch"
        );
        Ok(Some(run))
    }
    pub fn create_source_run(
        &mut self,
        id: &str,
        expected: &SourcePreview,
        session: &str,
    ) -> Result<(crate::state::Run, bool)> {
        if self.source_request(id).is_none() {
            preview(&self.data, &expected.request, &expected.options, session)?;
        }
        self.create_preflighted_source_run(id, expected, session)
    }
    pub(crate) fn create_preflighted_source_run(
        &mut self,
        id: &str,
        expected: &SourcePreview,
        session: &str,
    ) -> Result<(crate::state::Run, bool)> {
        valid_id(id)?;
        if let Some(run) = self.source_request(id) {
            ensure!(
                run.source_preview.as_ref() == Some(expected),
                "request ID belongs to different source launch settings"
            );
            return Ok((run.clone(), false));
        }
        ensure!(
            expected.execution_session.as_deref() == Some(session),
            "execution session changed after preview"
        );
        ensure!(
            preview_settings(&self.data, &expected.request, &expected.options, session)?
                == *expected,
            "source launch settings changed; preview again"
        );
        let l = &expected.settings;
        let mut run = self.build_run(&l.workstream_id, &l.cli, &l.cwd, session, Some(l.clone()))?;
        run.source_request_id = Some(id.into());
        run.source_stage = Some(SourceStage::Preparing);
        run.source_preview = Some(expected.clone());
        if matches!(expected.source, RunSource::Map { .. }) {
            run.detail = "Acquiring the selected ticket claim before launch".into();
        }
        self.insert_run(run).map(|r| (r, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn commander_fixture(d: &Path) -> (Store, SourceRequest) {
        let (mut store, _, _) = decision_fixture(d);
        let project = store.data.planning.maps[0].project_id.clone();
        let workstream = store.create_workstream(&project, "Build").unwrap();
        store
            .configure_project(
                &project,
                Some("local".into()),
                [("local".into(), d.to_str().unwrap().into())].into(),
            )
            .unwrap();
        store.data.planning.maps[0].default_workstream_id = Some(workstream.id);
        store.data.hub_cli = Some(crate::build_commander::HubCli {
            exe: "/bin/drover".into(),
            socket: d.join("hub.sock"),
        });
        let map_id = "decision-map".into();
        (store, SourceRequest::Commander { map_id })
    }
    #[test]
    fn the_spec_to_map_templates_read_as_a_map() {
        let map = include_str!("../.agents/skills/spec-to-map/references/map.md");
        let ticket = include_str!("../.agents/skills/spec-to-map/references/ticket.md");
        let fill = |template: &str, values: &[(&str, &str)]| {
            let filled = values
                .iter()
                .fold(template.to_owned(), |text, (name, value)| {
                    text.replace(&format!("<{name}>"), value)
                });
            assert!(!filled.contains('<'), "unfilled placeholder in {filled}");
            filled
        };
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("issues")).unwrap();
        let map = fill(
            map,
            &[
                ("effort title", "Synthetic effort"),
                ("what is true when every ticket is resolved", "It works."),
                ("spec link", "[spec](spec.md)"),
            ],
        );
        // Recording a decision appends its link under this heading.
        assert!(map.contains("\n## Decisions so far\n"));
        std::fs::write(dir.path().join("map.md"), map).unwrap();
        // The skill deletes the `Blocked by:` line of a ticket with no blockers.
        let unblocked = ticket.replace("Blocked by: <blockers>\n", "");
        for (file, template, kind, blockers, owner) in [
            ("01-choose.md", unblocked.as_str(), "grilling", "", "yes"),
            ("02-slice.md", unblocked.as_str(), "build", "", "no"),
            ("03-next.md", ticket, "task", "01, 02", "no"),
        ] {
            let text = fill(
                template,
                &[
                    ("title", file),
                    ("type", kind),
                    ("blockers", blockers),
                    ("yes or no", owner),
                    (
                        "the end-to-end behaviour that works when this is done, or the question to answer",
                        "Behaviour.",
                    ),
                    ("a result that can be seen", "Seen."),
                ],
            );
            std::fs::write(dir.path().join("issues").join(file), text).unwrap();
        }
        let snapshot = snapshot_at(dir.path().to_str().unwrap(), "map.md").unwrap();
        assert_eq!(snapshot.title, "Synthetic effort");
        let read: Vec<_> = snapshot
            .tickets
            .iter()
            .map(|t| {
                (
                    t.number,
                    t.kind.as_str(),
                    t.status.as_str(),
                    t.blockers.clone(),
                    t.owner_decision,
                    t.frontier(),
                )
            })
            .collect();
        assert_eq!(
            read,
            [
                (1, "grilling", "open", vec![], true, true),
                (2, "build", "open", vec![], false, true),
                (3, "task", "open", vec![1, 2], false, false),
            ]
        );
    }
    fn commander_preview(store: &Store, request: &SourceRequest) -> Result<SourcePreview> {
        preview(&store.data, request, &SourceOptions::default(), "demo")
    }
    #[test]
    fn a_build_commander_launches_in_the_checkout_and_is_no_ticket_worker() {
        let d = fixture();
        let (mut store, request) = commander_fixture(d.path());
        let expected = commander_preview(&store, &request).unwrap();
        assert_eq!(expected.settings.host, "local");
        assert_eq!(expected.settings.workflow_name, "Build commander");
        assert!(expected
            .settings
            .final_prompt
            .contains("ID decision-map (source "));
        let (run, _) = store
            .create_source_run("commander-1", &expected, "demo")
            .unwrap();
        assert!(WorkerContext::for_run(&run).is_none());
        assert!(!run.is_map_ticket_run() && !run.holds_ticket_claim());
        assert!(held_run_tokens(&store.data.runs, "decision-map").is_empty());
        let archive = store
            .data
            .map_lifecycle_preview("decision-map", MapAction::Archive)
            .unwrap();
        assert_eq!((archive.runs, archive.claims), (1, 0));
        assert_eq!(archive.blockers[0].run_id, run.id);
    }
    #[test]
    fn only_one_live_build_commander_per_map_even_for_racing_confirmations() {
        let d = fixture();
        let (mut store, request) = commander_fixture(d.path());
        let first = commander_preview(&store, &request).unwrap();
        let second = first.clone();
        let (run, _) = store
            .create_source_run("commander-1", &first, "demo")
            .unwrap();
        let refused = store
            .create_preflighted_source_run("commander-2", &second, "demo")
            .unwrap_err();
        assert!(refused.to_string().contains(&run.id), "{refused:#}");
        // The accepted request itself replays.
        let (replayed, created) = store
            .create_source_run("commander-1", &first, "demo")
            .unwrap();
        assert_eq!((replayed.id, created), (run.id.clone(), false));
        let ends: [fn(&mut crate::state::Run); 3] = [
            |r| r.status = crate::state::RunStatus::Failed,
            |r| r.exited_ms = Some(1),
            |r| r.archived_ms = Some(1),
        ];
        for end in ends {
            let before = store.data.runs[0].clone();
            end(&mut store.data.runs[0]);
            commander_preview(&store, &request).unwrap();
            store.data.runs[0] = before;
            assert!(commander_preview(&store, &request).is_err());
        }
    }
    /// The launch preview reads the limits out of the task, up to the next heading.
    #[test]
    fn a_build_commanders_task_states_its_limits_before_the_owner_task() {
        let d = fixture();
        let (store, request) = commander_fixture(d.path());
        let options = SourceOptions {
            prompt: Some("Owner task once".into()),
            ..Default::default()
        };
        let task = preview(&store.data, &request, &options, "demo")
            .unwrap()
            .settings
            .prompt;
        let heading = "## What the invocation authorizes\n";
        let (_, from_limits) = task.split_once(heading).expect("the limits heading");
        let (limits, rest) = from_limits.split_once("\n## ").expect("a next heading");
        let skill = include_str!("../.agents/skills/build-commander/SKILL.md");
        assert!(skill.contains(&format!("{heading}{limits}\n## ")));
        assert!(rest.ends_with("Owner task once"));
    }
    #[test]
    fn a_cleared_commander_conversation_stays_the_maps_commander() {
        let d = fixture();
        let (mut store, request) = commander_fixture(d.path());
        let expected = commander_preview(&store, &request).unwrap();
        let (run, _) = store
            .create_source_run("commander-1", &expected, "demo")
            .unwrap();
        let pane: crate::herdr::Pane = serde_json::from_value(serde_json::json!({
            "pane_id": "p", "terminal_id": "t", "focused": false,
            "agent": "claude", "agent_session": "second"
        }))
        .unwrap();
        let before = store.data.clone();
        let successor = store.replace_conversation(&run.id, &pane).unwrap().new;
        assert_eq!(successor.source_preview, Some(expected));
        let refused = commander_preview(&store, &request).unwrap_err().to_string();
        assert!(refused.contains(&successor.id), "{refused}");
        assert!(WorkerContext::for_run(&successor).is_none());
        assert!(!successor.is_map_ticket_run() && !successor.holds_ticket_claim());
        assert!(held_run_tokens(&store.data.runs, "decision-map").is_empty());
        let events = crate::ledger::changes(&before, &store.data);
        assert!(!events.iter().any(|e| e.kind == "commander_launch"));
    }
    #[test]
    fn a_build_commander_is_refused_where_it_cannot_run() {
        let d = fixture();
        let (mut store, request) = commander_fixture(d.path());
        let map = store.data.planning.maps[0].clone();
        let mut refusal = |change: fn(&mut TrackedMap)| {
            change(&mut store.data.planning.maps[0]);
            let error = commander_preview(&store, &request).unwrap_err().to_string();
            store.data.planning.maps[0] = map.clone();
            error
        };
        assert!(refusal(|m| m.source.host = "remote".into()).contains("on host remote"));
        assert!(refusal(|m| m.archive = Some(MapArchive { at_ms: 1 })).contains("archived"));
        assert!(refusal(|m| m.unavailable = Some("gone".into())).contains("cannot be verified"));
        assert!(refusal(|m| m.default_workstream_id = None).contains("default workstream"));

        // `wayfinder` dispatches into the default, so an override cannot replace it.
        let project = map.project_id.clone();
        let spare = store.create_workstream(&project, "Spare").unwrap().id;
        let default_ws = map.default_workstream_id.clone().unwrap();
        store
            .data
            .workstreams
            .iter_mut()
            .find(|w| w.id == default_ws)
            .unwrap()
            .archive = Some(crate::lifecycle::Archive {
            at_ms: 1,
            action_id: "test".into(),
            cascade: None,
        });
        let options = SourceOptions {
            workstream_id: Some(spare),
            ..Default::default()
        };
        let refused = preview(&store.data, &request, &options, "demo").unwrap_err();
        assert!(refused.to_string().contains("archived"), "{refused:#}");
    }
    #[test]
    fn batch_is_bounded_ascending_and_distinct() {
        let t = |n| BatchTicket {
            ticket: n,
            prompt: None,
        };
        let sorted = normalize_batch(vec![t(3), t(1), t(2)]).unwrap();
        assert_eq!(
            sorted.iter().map(|t| t.ticket).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert!(normalize_batch(vec![]).is_err());
        assert!(normalize_batch(vec![t(1), t(1)]).is_err());
        assert!(normalize_batch((1..=8).map(t).collect()).is_ok());
        assert!(normalize_batch((1..=9).map(t).collect()).is_err());
    }
    #[test]
    fn an_unregistered_map_id_is_reported_as_unknown_map() {
        let data = StateData::default();
        let error = data
            .map_lifecycle_preview("missing", MapAction::Archive)
            .unwrap_err();
        assert_eq!(error.to_string(), "unknown map");
        let request = SourceRequest::Map {
            map_id: "missing".into(),
            ticket: 1,
        };
        assert_eq!(
            ticket_digest(&data, &request).unwrap_err().to_string(),
            "unknown map"
        );
    }
    fn fixture() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("issues")).unwrap();
        std::fs::write(
            d.path().join("map.md"),
            "# Synthetic plan\n\n## Notes\nFixture only.\n",
        )
        .unwrap();
        for (n, kind, status, extra) in [
            (1, "build", "open", ""),
            (2, "task", "open", ""),
            (3, "task", "open", "Blocked by: 1\n"),
            (4, "build", "claimed", ""),
            (5, "grilling", "open", "Owner decision: yes\n"),
        ] {
            std::fs::write(d.path().join(format!("issues/{n:02}-ticket.md")), format!("# Ticket {n}\n\nType: {kind}\nStatus: {status}\n{extra}\n## Demo\nKeep this content.\nDrover claim: prose-example\n")).unwrap();
        }
        d
    }
    fn read(d: &Path) -> MapSnapshot {
        snapshot_at(d.to_str().unwrap(), "map.md").unwrap()
    }
    fn decision_fixture(d: &Path) -> (Store, String, DecisionRecord) {
        let mut store = Store::open(d.join("state.json")).unwrap();
        let project = store.create_project("Decision metadata").unwrap();
        let snapshot = read(d);
        let source = MapSource {
            host: "local".into(),
            checkout: d.to_str().unwrap().into(),
            path: "map.md".into(),
            spoke_id: None,
            herdr_session: "demo".into(),
        };
        let map = TrackedMap {
            id: "decision-map".into(),
            project_id: project.id.clone(),
            source,
            default_workstream_id: None,
            snapshot: Some(snapshot.clone()),
            unavailable: None,
            last_checked_ms: 0,
            attention_since_ms: None,
            source_problem_since_ms: None,
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: Some(snapshot.location.clone()),
            registration_revision: 1,
            archive: None,
        };
        let record = DecisionRecord::new(
            &map.id,
            5,
            DecisionAuthority::for_map(&map).unwrap(),
            snapshot.revision,
            "Private fixture choice never stored in hub state",
        );
        store.data.planning.maps.push(map);
        store.save().unwrap();
        (store, project.id, record)
    }
    #[test]
    fn decision_admission_is_durable_private_immutable_and_never_repeats_unknown() {
        let d = fixture();
        let (mut store, _, record) = decision_fixture(d.path());
        assert!(!store
            .admit_decision("legacy-unknown", record.clone())
            .unwrap());
        assert!(!store.data.planning.decisions.contains_key("legacy-unknown"));
        store
            .prepare_decision("decision-once", record.clone())
            .unwrap();
        let path = d.path().join("state.json");
        let saved = std::fs::read(&path).unwrap();
        assert!(!String::from_utf8(saved.clone())
            .unwrap()
            .contains("Private fixture choice"));
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(store
            .admit_decision("decision-once", record.clone())
            .is_err());
        assert_eq!(
            store.data.planning.decisions["decision-once"].phase,
            DecisionPhase::Prepared
        );
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, saved).unwrap();
        assert!(store
            .admit_decision("decision-once", record.clone())
            .unwrap());
        assert!(!store
            .admit_decision("decision-once", record.clone())
            .unwrap());
        store
            .observe_decision("decision-once", DecisionPhase::Uncertain)
            .unwrap();
        let mut changed = record.clone();
        changed.answer_hash = "sha256:another".into();
        assert!(store.admit_decision("decision-once", changed).is_err());
        drop(store);
        let mut store = Store::open(&path).unwrap();
        assert_eq!(
            store.data.planning.decisions["decision-once"].phase,
            DecisionPhase::Uncertain
        );
        assert!(!store.admit_decision("decision-once", record).unwrap());
        assert!(store
            .observe_decision("decision-once", DecisionPhase::Prepared)
            .is_err());
        store
            .observe_decision("decision-once", DecisionPhase::Committed)
            .unwrap();
        store
            .observe_decision("decision-once", DecisionPhase::Uncertain)
            .unwrap();
        assert_eq!(
            store.data.planning.decisions["decision-once"].phase,
            DecisionPhase::Committed
        );
    }
    fn claimed_owner_ticket(d: &tempfile::TempDir, token: &str) -> (Store, MapSource) {
        let (mut s, source, _, _) = reuse_fixture(d);
        let path = d.path().join("issues/05-ticket.md");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            text.replace(
                "Status: open\n",
                &format!("Status: claimed\nDrover claim: {token}\n"),
            ),
        )
        .unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        (s, source)
    }
    fn resolve_five(d: &Path, answer: &str) -> Result<SourceReply> {
        let snapshot = read(d);
        execute_sync(SourceOperation::Resolve {
            checkout: d.to_str().unwrap().into(),
            path: "map.md".into(),
            location: snapshot.location,
            ticket: 5,
            revision: snapshot.revision,
            request_id: "decide-claimed".into(),
            answer: answer.into(),
            held_claim: None,
        })
    }
    #[test]
    fn an_external_or_stale_claim_is_not_a_pending_decision_and_cannot_be_resolved() {
        for token in ["external", "stale-run-gone"] {
            let d = fixture();
            let (s, _) = claimed_owner_ticket(&d, token);
            let t = s.data.planning.maps[0]
                .snapshot
                .as_ref()
                .unwrap()
                .tickets
                .iter()
                .find(|t| t.number == 5)
                .unwrap()
                .clone();
            assert_eq!(t.reason.as_deref(), Some("claimed"), "real snapshot reason");
            assert!(!t.decision_pending(), "{token}");
            assert_eq!(t.decision_since_ms, None, "{token}");
            let before = std::fs::read(d.path().join("issues/05-ticket.md")).unwrap();
            let map_before = std::fs::read(d.path().join("map.md")).unwrap();
            assert!(resolve_five(d.path(), "Use green").is_err(), "{token}");
            assert_eq!(
                std::fs::read(d.path().join("issues/05-ticket.md")).unwrap(),
                before
            );
            assert_eq!(std::fs::read(d.path().join("map.md")).unwrap(), map_before);
        }
    }
    #[test]
    fn a_claim_held_by_a_run_of_this_map_stays_a_pending_decision() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        map_run(&mut s, 5, "run-token");
        let snapshot = read(d.path());
        execute_sync(SourceOperation::Claim {
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            ticket: 5,
            revision: snapshot.revision,
            token: "run-token".into(),
        })
        .unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        let t = s.data.planning.maps[0]
            .snapshot
            .as_ref()
            .unwrap()
            .tickets
            .iter()
            .find(|t| t.number == 5)
            .unwrap()
            .clone();
        assert!(t.decision_pending());
        assert!(t.decision_since_ms.is_some());
        // Resolve needs the hub's matching token; the file's claim line is then dropped.
        let snapshot = read(d.path());
        let op = |held: Option<&str>| SourceOperation::Resolve {
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            location: snapshot.location.clone(),
            ticket: 5,
            revision: snapshot.revision.clone(),
            request_id: format!("decide-{}", held.unwrap_or("none")),
            answer: "Use green".into(),
            held_claim: held.map(str::to_owned),
        };
        assert!(execute_sync(op(None)).is_err());
        assert!(execute_sync(op(Some("other"))).is_err());
        execute_sync(op(Some("run-token"))).unwrap();
        let text = std::fs::read_to_string(d.path().join("issues/05-ticket.md")).unwrap();
        assert!(text.contains("Status: resolved") && !text.contains("Status: claimed"));
    }
    #[test]
    fn decision_preparation_preserves_frontier_claim_and_blocker_guards() {
        let d = fixture();
        let (mut store, _, record) = decision_fixture(d.path());
        for (claim, reason) in [
            (Some("external-claim"), None),
            (None, Some("blocked by unresolved tickets")),
        ] {
            let ticket = store.data.planning.maps[0]
                .snapshot
                .as_mut()
                .unwrap()
                .tickets
                .iter_mut()
                .find(|row| row.number == 5)
                .unwrap();
            ticket.claim = claim.map(str::to_owned);
            ticket.reason = reason.map(str::to_owned);
            assert!(store
                .prepare_decision("ineligible", record.clone())
                .is_err());
            assert!(!store.data.planning.decisions.contains_key("ineligible"));
        }
    }
    #[test]
    fn explicit_decision_preparation_allows_every_frontier_work_type() {
        let d = fixture();
        let (mut store, _, record) = decision_fixture(d.path());
        for kind in ["build", "task", "research", "prototype", "grilling"] {
            let ticket = store.data.planning.maps[0]
                .snapshot
                .as_mut()
                .unwrap()
                .tickets
                .iter_mut()
                .find(|row| row.number == 5)
                .unwrap();
            ticket.owner_decision = false;
            ticket.kind = kind.into();
            ticket.reason = None;
            store
                .prepare_decision(&format!("explicit-{kind}"), record.clone())
                .unwrap();
        }
    }
    #[test]
    fn decision_inspection_reads_receipts_without_completing_partial_source_writes() {
        let d = fixture();
        let (_, _, record) = decision_fixture(d.path());
        let map = d.path().join("map.md");
        let ticket = d.path().join("issues/05-ticket.md");
        let inspect = SourceOperation::InspectDecision {
            checkout: record.authority.checkout.clone(),
            path: "map.md".into(),
            location: record.authority.location.clone(),
            ticket: 5,
            request_id: "read-only".into(),
            answer_hash: record.answer_hash.clone(),
            legacy_hash: record.legacy_hash.clone(),
        };
        assert_eq!(
            execute_sync(inspect.clone()).unwrap().decision,
            Some(DecisionMarkers::Absent)
        );
        assert!(
            !d.path().join("issues/.drover-planning").exists(),
            "read-only inspection must not create a source lock or marker"
        );
        let original = std::fs::read(&map).unwrap();
        execute_sync(SourceOperation::Resolve {
            checkout: record.authority.checkout.clone(),
            path: "map.md".into(),
            location: record.authority.location.clone(),
            ticket: 5,
            revision: record.revision.clone(),
            request_id: "read-only".into(),
            answer: "Private fixture choice never stored in hub state".into(),
            held_claim: None,
        })
        .unwrap();
        assert_eq!(
            execute_sync(inspect.clone()).unwrap().decision,
            Some(DecisionMarkers::Committed)
        );
        std::fs::write(&map, original).unwrap();
        let before = (
            std::fs::read(&map).unwrap(),
            std::fs::read(&ticket).unwrap(),
        );
        for _ in 0..2 {
            assert_eq!(
                execute_sync(inspect.clone()).unwrap().decision,
                Some(DecisionMarkers::Partial)
            );
            assert_eq!(
                (
                    std::fs::read(&map).unwrap(),
                    std::fs::read(&ticket).unwrap()
                ),
                before
            );
        }
    }
    #[test]
    fn decision_metadata_blocks_unsettled_deletion_and_is_removed_without_resurrection() {
        let d = fixture();
        let (mut store, project, record) = decision_fixture(d.path());
        store.prepare_decision("prepared", record.clone()).unwrap();
        store.admit_decision("prepared", record.clone()).unwrap();
        store.data.projects[0].archive = Some(crate::lifecycle::Archive {
            at_ms: 1,
            action_id: "archive".into(),
            cascade: None,
        });
        let target = crate::deletion::Target::Project(project);
        assert!(store.data.deletion_preview(&target).is_err());
        store
            .observe_decision("prepared", DecisionPhase::Refused)
            .unwrap();
        let preview = store.data.deletion_preview(&target).unwrap();
        store
            .delete_records(&preview, &preview.confirmation, &[])
            .unwrap();
        assert!(store.data.planning.maps.is_empty());
        assert!(store.data.planning.decisions.is_empty());
        assert!(store.prepare_decision("prepared", record.clone()).is_err());
        assert!(store.admit_decision("prepared", record).is_err());
        assert!(store
            .observe_decision("prepared", DecisionPhase::Committed)
            .is_err());
    }
    #[test]
    fn ticket_reuse_cannot_revive_prepared_or_uncertain_decision_intents() {
        let d = fixture();
        let (mut store, _, record) = decision_fixture(d.path());
        store.prepare_decision("prepared", record.clone()).unwrap();
        store.data.planning.maps[0].retired_numbers.insert(5);
        store.release_retired_ticket("decision-map", 5, 1).unwrap();
        assert_eq!(
            store.data.planning.decisions["prepared"].phase,
            DecisionPhase::Refused
        );
        assert!(!store.admit_decision("prepared", record.clone()).unwrap());
        store.prepare_decision("uncertain", record.clone()).unwrap();
        store.admit_decision("uncertain", record).unwrap();
        store
            .observe_decision("uncertain", DecisionPhase::Uncertain)
            .unwrap();
        store.data.planning.maps[0].retired_numbers.insert(5);
        assert!(store.release_retired_ticket("decision-map", 5, 1).is_err());
        assert!(store.data.planning.maps[0].retired_numbers.contains(&5));
    }
    #[test]
    fn planning_sidecars_are_git_ignored_and_legacy_cancellations_still_apply() {
        use std::process::Command;
        let dir = fixture();
        assert!(Command::new("git")
            .args(["-c", "init.templateDir=", "init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success());
        let untracked = || {
            let output = Command::new("git")
                .args([
                    "-c",
                    "core.excludesFile=/dev/null",
                    "ls-files",
                    "--others",
                    "--exclude-standard",
                ])
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(output.status.success());
            output.stdout
        };
        let before = untracked();
        let checkout = dir.path().to_str().unwrap().to_owned();
        for token in ["first", "second", "third"] {
            execute_sync(SourceOperation::Claim {
                checkout: checkout.clone(),
                path: "map.md".into(),
                ticket: 2,
                revision: read(dir.path()).revision,
                token: token.into(),
            })
            .unwrap();
            execute_sync(SourceOperation::Release {
                checkout: checkout.clone(),
                path: "map.md".into(),
                ticket: 2,
                token: token.into(),
            })
            .unwrap();
        }
        assert_eq!(
            untracked(),
            before,
            "planning lock/cancellation files leaked into git status"
        );
        std::fs::write(
            dir.path().join("map.md.drover-cancelled.legacy"),
            "cancelled",
        )
        .unwrap();
        assert!(execute_sync(SourceOperation::Claim {
            checkout: checkout.clone(),
            path: "map.md".into(),
            ticket: 2,
            revision: read(dir.path()).revision,
            token: "legacy".into()
        })
        .is_err());
        std::fs::write(
            dir.path().join("map.md.drover-decision-cancelled.5.legacy"),
            "cancelled",
        )
        .unwrap();
        let snapshot = read(dir.path());
        assert!(execute_sync(SourceOperation::Resolve {
            checkout,
            path: "map.md".into(),
            location: snapshot.location,
            ticket: 5,
            revision: snapshot.revision,
            request_id: "legacy".into(),
            answer: "Old refusal".into(),
            held_claim: None,
        })
        .unwrap_err()
        .is::<DecisionRefused>());
    }

    #[test]
    fn legacy_marker_hashes_match_the_persisted_rust_195_vectors() {
        for (answer, expected) in [
            ("", "bd60acb658c79e45"),
            ("Use green", "b50599ca9b92e684"),
            ("abc", "4aa3e4b34416e6c9"),
            ("αβγ", "8244dfe76692d0bc"),
            (
                "a longer answer with enough bytes to cross several blocks",
                "ecc580cc6f08ce95",
            ),
        ] {
            assert_eq!(legacy_decision_digest(answer.as_bytes()), expected);
        }
    }

    #[test]
    fn decisions_use_stable_sha256_markers_and_finish_legacy_partial_writes() {
        let old = fixture();
        let legacy = "<!-- drover-decision:5:legacy:b50599ca9b92e684 -->";
        std::fs::write(old.path().join("issues/05-ticket.md"),format!("# Legacy\nType: task\nStatus: resolved\nOwner decision: yes\n\n## Answer\n\nUse green\n\n{legacy}\n")).unwrap();
        let snapshot = read(old.path());
        execute_sync(SourceOperation::Resolve {
            checkout: old.path().to_str().unwrap().into(),
            path: "map.md".into(),
            location: snapshot.location,
            ticket: 5,
            revision: "old preview".into(),
            request_id: "legacy".into(),
            answer: "Use green".into(),
            held_claim: None,
        })
        .unwrap();
        assert!(std::fs::read_to_string(old.path().join("map.md"))
            .unwrap()
            .contains(legacy));
        let fresh = fixture();
        let snapshot = read(fresh.path());
        execute_sync(SourceOperation::Resolve {
            checkout: fresh.path().to_str().unwrap().into(),
            path: "map.md".into(),
            location: snapshot.location,
            ticket: 5,
            revision: snapshot.revision,
            request_id: "stable".into(),
            answer: "Use green".into(),
            held_claim: None,
        })
        .unwrap();
        let marker="<!-- drover-decision:5:stable:sha256:532794f1571c02cdd8b4602200081220d9bd7eb1c0539be4a1a7c93bbc548ee6 -->";
        assert!(
            std::fs::read_to_string(fresh.path().join("issues/05-ticket.md"))
                .unwrap()
                .contains(marker),
            "decision marker is not the specified SHA-256 digest"
        );
    }

    #[test]
    fn maps_sharing_an_issues_directory_serialize_claims() {
        let dir = fixture();
        std::fs::copy(dir.path().join("map.md"), dir.path().join("other.md")).unwrap();
        let held = SourceLock::acquire(
            &dir.path().join("map.md"),
            &dir.path().canonicalize().unwrap(),
        )
        .unwrap();
        let revision = snapshot_at(dir.path().to_str().unwrap(), "other.md")
            .unwrap()
            .revision;
        let checkout = dir.path().to_str().unwrap().to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        let (entered, started) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            entered.send(()).unwrap();
            let result = execute_sync(SourceOperation::Claim {
                checkout,
                path: "other.md".into(),
                ticket: 2,
                revision,
                token: "other-map".into(),
            });
            tx.send(result).unwrap();
        });
        started.recv().unwrap();
        let early = rx.recv_timeout(std::time::Duration::from_millis(500));
        drop(held);
        worker.join().unwrap();
        assert!(
            early.is_err(),
            "another map bypassed the shared ticket lock"
        );
        assert!(rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap()
            .is_ok());
    }

    #[test]
    fn dispatch_sources_reject_control_bytes_in_ticket_and_map_paths() {
        let dir = fixture();
        let ticket = dir.path().join("issues/02-ticket.md");
        for name in ["02-bad\u{1b}[201~.md", "02-bad\u{8}.md"] {
            let bad = dir.path().join("issues").join(name);
            std::fs::rename(&ticket, &bad).unwrap();
            assert!(
                snapshot_at(dir.path().to_str().unwrap(), "map.md").is_err(),
                "control bytes reached a dispatch ticket path"
            );
            std::fs::rename(&bad, &ticket).unwrap();
        }
        let issues = dir.path().join("issues");
        let shared = dir.path().join("shared\u{8}");
        std::fs::rename(&issues, &shared).unwrap();
        std::os::unix::fs::symlink(&shared, &issues).unwrap();
        assert!(
            snapshot_at(dir.path().to_str().unwrap(), "map.md").is_err(),
            "resolved ticket directory controls reached dispatch paths"
        );
        std::fs::remove_file(&issues).unwrap();
        std::fs::rename(&shared, &issues).unwrap();
        std::fs::rename(dir.path().join("map.md"), dir.path().join("map\u{8}.md")).unwrap();
        assert!(
            snapshot_at(dir.path().to_str().unwrap(), "map\u{8}.md").is_err(),
            "control bytes reached a dispatch map path"
        );
    }

    #[test]
    fn owner_decision_pointer_uses_the_same_trimmed_answer_as_the_ticket() {
        let dir = fixture();
        let snapshot = read(dir.path());
        execute_sync(SourceOperation::Resolve {
            checkout: dir.path().to_str().unwrap().into(),
            path: "map.md".into(),
            location: snapshot.location,
            ticket: 5,
            revision: snapshot.revision,
            request_id: "trimmed".into(),
            answer: "\n   Use green\n".into(),
            held_claim: None,
        })
        .unwrap();
        assert!(
            std::fs::read_to_string(dir.path().join("map.md"))
                .unwrap()
                .contains(" · Use green "),
            "decision map pointer omitted its summary"
        );
        assert!(
            std::fs::read_to_string(dir.path().join("issues/05-ticket.md"))
                .unwrap()
                .contains("## Answer\n\nUse green\n")
        );
    }

    #[test]
    fn claim_and_release_preserve_unrelated_markdown_bytes() {
        let dir = fixture();
        let checkout = dir.path().to_str().unwrap().to_owned();
        let file = dir.path().join("issues/02-ticket.md");
        for (index, text) in [
            "# Ticket\nType: build\nStatus: open\n\n## Demo\nKeep prose.\n",
            "# Ticket\r\nType: build\r\nStatus: open\r\n\r\n## Demo\r\nKeep prose.\r\n",
            "# Ticket\nType: build\r\nStatus:  open  \r\n\n## Demo\nKeep prose.",
            "# Ticket\nType: build\nStatus: open",
        ]
        .into_iter()
        .enumerate()
        {
            let token = format!("roundtrip{index}");
            std::fs::write(&file, text).unwrap();
            execute_sync(SourceOperation::Claim {
                checkout: checkout.clone(),
                path: "map.md".into(),
                ticket: 2,
                revision: read(dir.path()).revision,
                token: token.clone(),
            })
            .unwrap();
            execute_sync(SourceOperation::Release {
                checkout: checkout.clone(),
                path: "map.md".into(),
                ticket: 2,
                token: token.clone(),
            })
            .unwrap();
            assert_eq!(
                std::fs::read_to_string(&file).unwrap(),
                text,
                "claim/release rewrote unrelated whitespace"
            );
        }
    }

    #[test]
    fn draft_names_are_ignored_and_invalid_ticket_numbers_name_the_file() {
        let dir = fixture();
        std::fs::write(dir.path().join("issues/-draft.md"), "draft").unwrap();
        assert_eq!(
            snapshot_at(dir.path().to_str().unwrap(), "map.md")
                .unwrap()
                .tickets
                .len(),
            5
        );
        for name in ["00-template.md", "20241202120000-idea.md"] {
            let file = dir.path().join("issues").join(name);
            std::fs::write(&file, "template").unwrap();
            let error =
                source_error(snapshot_at(dir.path().to_str().unwrap(), "map.md").unwrap_err());
            assert!(
                error.message.contains(name),
                "ticket error omitted {name}: {}",
                error.message
            );
            std::fs::remove_file(file).unwrap();
        }
    }

    #[test]
    fn a_claim_cannot_bypass_an_unreadable_cancellation_marker() {
        let dir = fixture();
        let marker = dir.path().join("map.md.drover-cancelled.cancelled");
        std::os::unix::fs::symlink(&marker, &marker).unwrap();
        assert!(
            execute_sync(SourceOperation::Claim {
                checkout: dir.path().to_str().unwrap().into(),
                path: "map.md".into(),
                ticket: 2,
                revision: read(dir.path()).revision,
                token: "cancelled".into()
            })
            .is_err(),
            "stat failure bypassed the cancellation barrier"
        );
        assert_eq!(read(dir.path()).tickets[1].status, "open");
    }

    #[test]
    fn releasing_a_deleted_ticket_is_complete_and_still_cancels_late_claims() {
        let dir = fixture();
        let checkout = dir.path().to_str().unwrap().to_owned();
        let claim = SourceOperation::Claim {
            checkout: checkout.clone(),
            path: "map.md".into(),
            ticket: 2,
            revision: read(dir.path()).revision,
            token: "gone".into(),
        };
        execute_sync(claim.clone()).unwrap();
        std::fs::remove_file(dir.path().join("issues/02-ticket.md")).unwrap();
        let released = execute_sync(SourceOperation::Release {
            checkout,
            path: "map.md".into(),
            ticket: 2,
            token: "gone".into(),
        })
        .unwrap();
        assert!(!released
            .snapshot
            .unwrap()
            .tickets
            .iter()
            .any(|t| t.number == 2));
        assert!(execute_sync(claim)
            .unwrap_err()
            .to_string()
            .contains("cancelled"));
    }

    #[test]
    fn decision_identity_uses_host_spoke_and_canonical_source_not_transport_aliases() {
        let source = MapSource {
            host: "host".into(),
            checkout: "/checkout-alias".into(),
            path: "map-alias.md".into(),
            spoke_id: Some("stable-spoke".into()),
            herdr_session: "old-selector".into(),
        };
        let authority = DecisionAuthority {
            registration: source,
            registration_revision: 4,
            checkout: "/canonical-checkout".into(),
            location: "/canonical-checkout/map.md".into(),
        };
        let mut alias = authority.clone();
        alias.registration.checkout = "/another-alias".into();
        alias.registration.path = "other-map-alias.md".into();
        alias.registration.herdr_session = "new-selector".into();
        assert!(authority.same_authority(&alias));
        for field in 0..5 {
            let mut changed = alias.clone();
            match field {
                0 => changed.registration.host = "another-host".into(),
                1 => changed.registration.spoke_id = Some("another-spoke".into()),
                2 => changed.checkout = "/another-checkout".into(),
                3 => changed.location = "/another-map.md".into(),
                _ => changed.registration_revision += 1,
            };
            assert!(!authority.same_authority(&changed));
        }
    }
    #[test]
    fn decision_retries_cannot_follow_a_retargeted_canonical_source_even_with_own_marker() {
        let d = fixture();
        let alias = d.path().join("alias.md");
        std::os::unix::fs::symlink(d.path().join("map.md"), &alias).unwrap();
        let op = SourceOperation::Resolve {
            checkout: d.path().to_str().unwrap().into(),
            path: "alias.md".into(),
            location: read(d.path()).location,
            ticket: 5,
            revision: read(d.path()).revision,
            request_id: "original-source".into(),
            answer: "Keep original source".into(),
            held_claim: None,
        };
        execute_sync(op.clone()).unwrap();
        let other = d.path().join("other");
        std::fs::create_dir_all(other.join("issues")).unwrap();
        std::fs::write(other.join("map.md"), "# Replacement map\n").unwrap();
        std::fs::copy(
            d.path().join("issues/05-ticket.md"),
            other.join("issues/05-ticket.md"),
        )
        .unwrap();
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(other.join("map.md"), &alias).unwrap();
        let error = execute_sync(op).unwrap_err();
        assert!(!error.is::<DecisionRefused>());
        assert!(error.to_string().contains("canonical source changed"));
        assert_eq!(
            std::fs::read_to_string(other.join("map.md")).unwrap(),
            "# Replacement map\n"
        );
    }
    #[test]
    fn map_attention_age_survives_membership_priority_failure_and_restart() {
        let d = fixture();
        let path = d.path().join("state.json");
        let mut store = Store::open(&path).unwrap();
        let project = store.create_project("Attention fixture").unwrap();
        let source = MapSource {
            host: "local".into(),
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            spoke_id: None,
            herdr_session: "fixture".into(),
        };
        store.data.planning.maps.push(TrackedMap {
            id: "attention".into(),
            project_id: project.id.clone(),
            source: source.clone(),
            default_workstream_id: None,
            snapshot: None,
            unavailable: None,
            last_checked_ms: 0,
            attention_since_ms: None,
            source_problem_since_ms: None,
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
            archive: None,
        });
        let observed = store
            .observe_map("attention", &source, Ok(read(d.path())))
            .unwrap();
        assert_eq!(
            observed
                .snapshot
                .as_ref()
                .unwrap()
                .tickets
                .iter()
                .filter(|t| t.frontier())
                .count(),
            3
        );
        assert!(observed.attention_since_ms.is_some());
        // A fixed historical age makes reset/preservation assertions independent of clock resolution.
        store
            .planning_edit(|data| {
                data.planning.maps[0].attention_since_ms = Some(41);
                Ok(())
            })
            .unwrap();
        let operation = |release| {
            if release {
                SourceOperation::Release {
                    checkout: source.checkout.clone(),
                    path: source.path.clone(),
                    ticket: 1,
                    token: "claim-fixture".into(),
                }
            } else {
                SourceOperation::Claim {
                    checkout: source.checkout.clone(),
                    path: source.path.clone(),
                    ticket: 1,
                    revision: read(d.path()).revision,
                    token: "claim-fixture".into(),
                }
            }
        };
        for release in [false, true] {
            execute_sync(operation(release)).unwrap();
            let map = store
                .observe_map("attention", &source, Ok(read(d.path())))
                .unwrap();
            assert_eq!(map.attention_since_ms, Some(41));
            assert_eq!(map.snapshot.unwrap().tickets[0].frontier(), release);
        }
        for priority in [crate::state::Priority::Parked, crate::state::Priority::Now] {
            store.set_project_priority(&project.id, priority).unwrap();
            assert_eq!(store.data.planning.maps[0].attention_since_ms, Some(41));
        }
        let one = d.path().join("issues/01-ticket.md");
        let text = std::fs::read_to_string(&one).unwrap();
        std::fs::write(&one, text.replace("Status: open", "Status: resolved")).unwrap();
        let unblocked = store
            .observe_map("attention", &source, Ok(read(d.path())))
            .unwrap();
        assert!(unblocked.snapshot.unwrap().tickets[2].frontier());
        assert_eq!(unblocked.attention_since_ms, Some(41));
        let down = store
            .observe_map(
                "attention",
                &source,
                Err(anyhow::anyhow!("fixture source unavailable")),
            )
            .unwrap();
        let problem_age = down.source_problem_since_ms;
        assert_eq!(down.attention_since_ms, Some(41));
        drop(store);
        let mut store = Store::open(&path).unwrap();
        let down_again = store
            .observe_map(
                "attention",
                &source,
                Err(anyhow::anyhow!("still unavailable")),
            )
            .unwrap();
        assert_eq!(down_again.source_problem_since_ms, problem_age);
        assert_eq!(down_again.attention_since_ms, Some(41));
        let recovered = store
            .observe_map("attention", &source, Ok(read(d.path())))
            .unwrap();
        assert_eq!(recovered.attention_since_ms, Some(41));
        assert!(recovered.source_problem_since_ms.is_none());
        for n in 1..=5 {
            std::fs::write(
                d.path().join(format!("issues/{n:02}-ticket.md")),
                format!("# Ticket {n}\nType: task\nStatus: resolved\n"),
            )
            .unwrap();
        }
        let empty = store
            .observe_map("attention", &source, Ok(read(d.path())))
            .unwrap();
        assert!(empty.attention_since_ms.is_none());
        let down = store
            .observe_map(
                "attention",
                &source,
                Err(anyhow::anyhow!("empty map unavailable")),
            )
            .unwrap();
        assert!(down.attention_since_ms.is_none());
        assert!(down.source_problem_since_ms.is_some());
        // An owner-only frontier starts a new age without authorizing agent dispatch.
        std::fs::write(
            one,
            "# Ticket 1\nType: task\nStatus: open\nOwner decision: yes\n",
        )
        .unwrap();
        let owner = store
            .observe_map("attention", &source, Ok(read(d.path())))
            .unwrap();
        assert!(owner.attention_since_ms.unwrap() > 41);
        assert!(owner.snapshot.as_ref().unwrap().tickets[0].frontier());
        assert!(owner.snapshot.as_ref().unwrap().tickets[0].dispatch_eligible());
        let age = owner.attention_since_ms;
        drop(store);
        assert_eq!(
            Store::open(path).unwrap().data.planning.maps[0].attention_since_ms,
            age
        );
    }

    #[test]
    fn legacy_map_age_migration_uses_recorded_observation_once() {
        let d = fixture();
        let path = d.path().join("state.json");
        let mut store = Store::open(&path).unwrap();
        let project = store.create_project("Legacy map").unwrap();
        let mut snapshot = read(d.path());
        snapshot.read_ms = 17;
        let map = serde_json::json!({
            "id":"legacy", "project_id":project.id,
            "source":{"host":"local","checkout":d.path(),"path":"map.md","spoke_id":null,"herdr_session":"fixture"},
            "default_workstream_id":null,"snapshot":snapshot,"unavailable":"source down",
            "last_checked_ms":19,"retired_numbers":[]
        });
        let mut state = serde_json::to_value(&store.data).unwrap();
        state["planning"]["maps"] = serde_json::json!([map]);
        std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        drop(store);
        let migrated = Store::open(&path).unwrap();
        assert_eq!(migrated.data.planning.maps[0].attention_since_ms, Some(17));
        assert_eq!(
            migrated.data.planning.maps[0].source_problem_since_ms,
            Some(17)
        );
        let persisted = std::fs::read(&path).unwrap();
        drop(migrated);
        let reopened = Store::open(&path).unwrap();
        assert_eq!(reopened.data.planning.maps[0].attention_since_ms, Some(17));
        assert_eq!(std::fs::read(path).unwrap(), persisted);
    }

    #[test]
    fn owner_decision_age_follows_frontier_eligibility_not_blocked_or_priority_age() {
        let d = fixture();
        let third = d.path().join("issues/03-ticket.md");
        let body = std::fs::read_to_string(&third)
            .unwrap()
            .replace("Blocked by: 1", "Blocked by: 1\nOwner decision: yes");
        std::fs::write(&third, body).unwrap();
        let mut store = Store::open(d.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let source = MapSource {
            host: "local".into(),
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            spoke_id: None,
            herdr_session: "demo".into(),
        };
        store.data.planning.maps.push(TrackedMap {
            id: "m".into(),
            project_id: p.id.clone(),
            source: source.clone(),
            default_workstream_id: None,
            snapshot: None,
            unavailable: None,
            last_checked_ms: 0,
            attention_since_ms: None,
            source_problem_since_ms: None,
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
            archive: None,
        });
        let first = store.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert!(first.snapshot.unwrap().tickets[2]
            .decision_since_ms
            .is_none());
        store.data.planning.maps[0]
            .snapshot
            .as_mut()
            .unwrap()
            .tickets[4]
            .decision_since_ms = Some(1);
        let one = d.path().join("issues/01-ticket.md");
        let open = std::fs::read_to_string(&one).unwrap();
        std::fs::write(&one, open.replace("Status: open", "Status: resolved")).unwrap();
        let eligible = store
            .observe_map("m", &source, Ok(read(d.path())))
            .unwrap()
            .snapshot
            .unwrap();
        let age = eligible.tickets[2].decision_since_ms.unwrap();
        assert!(age > eligible.tickets[4].decision_since_ms.unwrap());
        store
            .set_project_priority(&p.id, crate::state::Priority::Parked)
            .unwrap();
        assert_eq!(
            store
                .observe_map("m", &source, Ok(read(d.path())))
                .unwrap()
                .snapshot
                .unwrap()
                .tickets[2]
                .decision_since_ms,
            Some(age)
        );
        std::fs::write(&one, &open).unwrap();
        assert!(store
            .observe_map("m", &source, Ok(read(d.path())))
            .unwrap()
            .snapshot
            .unwrap()
            .tickets[2]
            .decision_since_ms
            .is_none());
        std::thread::sleep(std::time::Duration::from_millis(2));
        std::fs::write(&one, open.replace("Status: open", "Status: resolved")).unwrap();
        let renewed = store
            .observe_map("m", &source, Ok(read(d.path())))
            .unwrap()
            .snapshot
            .unwrap();
        assert!(renewed.tickets[2].decision_since_ms.unwrap() > age);
        assert_eq!(renewed.tickets[4].decision_since_ms, Some(1));
    }
    #[test]
    fn unchanged_map_refresh_keeps_last_valid_read_time_current_without_per_refresh_writes() {
        let d = fixture();
        let mut store = Store::open(d.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let source = MapSource {
            host: "local".into(),
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            spoke_id: None,
            herdr_session: "demo".into(),
        };
        store.data.planning.maps.push(TrackedMap {
            id: "m".into(),
            project_id: p.id.clone(),
            source: source.clone(),
            default_workstream_id: None,
            snapshot: None,
            unavailable: None,
            last_checked_ms: 0,
            attention_since_ms: None,
            source_problem_since_ms: None,
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
            archive: None,
        });
        store.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        let three_days = 3 * 24 * 3600 * 1000;
        let stale = now_ms() - three_days;
        store.data.planning.maps[0]
            .snapshot
            .as_mut()
            .unwrap()
            .read_ms = stale;
        let refreshed = store.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert!(refreshed.snapshot.unwrap().read_ms > stale + three_days / 2);
        let recent = now_ms() - 5_000;
        store.data.planning.maps[0]
            .snapshot
            .as_mut()
            .unwrap()
            .read_ms = recent;
        let again = store.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert_eq!(again.snapshot.unwrap().read_ms, recent);
    }
    #[tokio::test]
    async fn artifact_inspection_and_location_respect_the_stuck_filesystem_worker_cap() {
        let d = fixture();
        let file = d.path().join("map.md").to_str().unwrap().to_owned();
        let ops = [
            SourceOperation::InspectArtifact { path: file.clone() },
            SourceOperation::LocateArtifact {
                checkout: d.path().to_str().unwrap().into(),
                path: file,
            },
        ];
        // F4 #1: a private counter, so no other test's probe sees it full.
        static FULL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(3);
        for op in ops {
            let result = execute_in(&FULL, 3, op).await;
            let error = result.unwrap_err().to_string();
            assert!(error.contains("too many filesystem checks"), "{error}");
        }
    }
    #[test]
    fn blank_status_values_round_trip_through_claim_and_release() {
        for original in [
            "# T\nStatus: \n## Body\n",
            "# T\nStatus:   \r\n## Body\n",
            "# T\nStatus:",
            "# T\nStatus: open \n## Body\n",
        ] {
            let status = original
                .lines()
                .find_map(|l| l.strip_prefix("Status:"))
                .unwrap()
                .trim()
                .to_owned();
            let claimed = status_text(original, "claimed", None).unwrap();
            assert_eq!(claimed.matches("claimed").count(), 1);
            if status.is_empty() {
                assert!(!claimed.contains("claimed "), "{claimed:?}");
            }
            let released = status_text(&claimed, &status, None).unwrap();
            assert_eq!(released, original);
        }
    }
    fn big_ticket(d: &Path, n: u32, status_extra: &str, size: usize) -> PathBuf {
        let path = d.join(format!("issues/{n:02}-big.md"));
        let head = format!("# Big {n}\n\nType: build\nStatus: open\n{status_extra}\n## Body\n");
        let pad = size - head.len();
        std::fs::write(&path, format!("{head}{}", "x".repeat(pad))).unwrap();
        path
    }
    #[test]
    fn reported_93399_byte_ticket_is_readable_claimable_and_independent() {
        let d = fixture();
        let big = big_ticket(d.path(), 6, "", 93_399);
        assert_eq!(std::fs::metadata(&big).unwrap().len(), 93_399);
        let snapshot = read(d.path());
        let by = |n| snapshot.tickets.iter().find(|t| t.number == n).unwrap();
        assert!(by(6).dispatch_eligible());
        assert!(by(2).dispatch_eligible());
        let before = std::fs::read(&big).unwrap();
        execute_sync(SourceOperation::Claim {
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            ticket: 6,
            revision: snapshot.revision.clone(),
            token: "big-claim".into(),
        })
        .unwrap();
        let claimed = std::fs::read_to_string(&big).unwrap();
        assert!(claimed.len() > before.len() && claimed.contains("Drover claim: big-claim"));
        execute_sync(SourceOperation::Release {
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            ticket: 6,
            token: "big-claim".into(),
        })
        .unwrap();
        assert_eq!(std::fs::read(&big).unwrap(), before);
    }
    #[test]
    fn unsupported_ticket_is_isolated_and_never_unblocks_dependents() {
        let d = fixture();
        let huge = big_ticket(d.path(), 6, "", 200 * 1024);
        std::fs::write(
            d.path().join("issues/07-dep.md"),
            "# Dep\n\nType: task\nStatus: open\nBlocked by: 6\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("issues/08-dep2.md"),
            "# Dep2\n\nType: task\nStatus: open\nBlocked by: 7\n",
        )
        .unwrap();
        let before = std::fs::read(&huge).unwrap();
        let snapshot = read(d.path());
        let by = |n| snapshot.tickets.iter().find(|t| t.number == n).unwrap();
        assert!(by(2).dispatch_eligible());
        assert!(by(1).dispatch_eligible());
        assert_eq!(by(6).status, "unreadable");
        assert!(by(6).reason.as_deref().unwrap().contains("128 KiB"));
        assert!(by(6).path.ends_with("06-big.md"));
        assert!(!by(6).dispatch_eligible());
        assert!(!by(7).dispatch_eligible());
        assert!(!by(8).dispatch_eligible());
        let claim = |ticket, revision: &str| {
            execute_sync(SourceOperation::Claim {
                checkout: d.path().to_str().unwrap().into(),
                path: "map.md".into(),
                ticket,
                revision: revision.into(),
                token: "iso".into(),
            })
        };
        assert!(claim(6, &snapshot.revision).is_err());
        assert!(claim(7, &snapshot.revision).is_err());
        assert_eq!(std::fs::read(&huge).unwrap(), before);
        claim(2, &snapshot.revision).unwrap();
    }
    #[test]
    fn an_invalid_ticket_status_isolates_that_ticket_and_never_unblocks_dependents() {
        let d = fixture();
        let closed = d.path().join("issues/06-restore-candidate-ci.md");
        std::fs::write(
            &closed,
            "# Restore candidate CI\n\nType: build\nStatus: closed\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("issues/07-dep.md"),
            "# Dep\n\nType: task\nStatus: open\nBlocked by: 6\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("issues/08-dep2.md"),
            "# Dep2\n\nType: task\nStatus: open\nBlocked by: 7\n",
        )
        .unwrap();
        // A resolved ticket that depends on it stays resolved: its own row.
        let before = std::fs::read(&closed).unwrap();
        let snapshot = read(d.path());
        let by = |n| snapshot.tickets.iter().find(|t| t.number == n).unwrap();
        // The map still reads; independent tickets stay usable.
        assert!(by(1).dispatch_eligible() && by(2).dispatch_eligible());
        assert!(by(5).decision_pending());
        // The bad ticket names itself, the value and the supported values.
        let bad = by(6);
        assert_eq!(bad.status, "unreadable");
        assert!(bad.is_unreadable());
        let reason = bad.reason.as_deref().unwrap();
        for part in [
            "06-restore-candidate-ci.md",
            "\"closed\"",
            "open, claimed, resolved",
        ] {
            assert!(reason.contains(part), "{reason}");
        }
        assert!(bad.path.ends_with("06-restore-candidate-ci.md"));
        // Never a frontier row, never dispatchable, no decision pending.
        assert!(!bad.frontier() && !bad.dispatch_eligible() && !bad.decision_pending());
        // Dependents stay blocked, transitively: unknown is not resolved.
        assert!(!by(7).dispatch_eligible() && !by(8).dispatch_eligible());
        assert!(by(7)
            .reason
            .as_deref()
            .unwrap()
            .contains("unreadable ticket 6"));
        assert!(by(8)
            .reason
            .as_deref()
            .unwrap()
            .contains("blocked by unresolved"));
        // No action touches the bad ticket or its dependents.
        let claim = |ticket, revision: &str| {
            execute_sync(SourceOperation::Claim {
                checkout: d.path().to_str().unwrap().into(),
                path: "map.md".into(),
                ticket,
                revision: revision.into(),
                token: "invalid-status".into(),
            })
        };
        assert!(claim(6, &snapshot.revision).is_err());
        assert!(claim(7, &snapshot.revision).is_err());
        assert_eq!(std::fs::read(&closed).unwrap(), before);
        claim(2, &snapshot.revision).unwrap();
        // Correcting the source recomputes the row and unblocks its dependent.
        std::fs::write(
            &closed,
            "# Restore candidate CI\n\nType: build\nStatus: resolved\n",
        )
        .unwrap();
        let fixed = read(d.path());
        let by = |n| fixed.tickets.iter().find(|t| t.number == n).unwrap();
        assert_eq!(by(6).status, "resolved");
        assert!(by(7).dispatch_eligible());
        assert_ne!(fixed.revision, snapshot.revision);
    }
    #[test]
    fn a_misspelled_status_is_also_named_but_other_malformed_metadata_still_fails_the_map() {
        let d = fixture();
        for (status, shown) in [("Open", "\"Open\""), ("done", "\"done\"")] {
            std::fs::write(
                d.path().join("issues/06-odd.md"),
                format!("# Odd\n\nType: build\nStatus: {status}\n"),
            )
            .unwrap();
            let snapshot = read(d.path());
            let row = snapshot.tickets.iter().find(|t| t.number == 6).unwrap();
            assert!(row.reason.as_deref().unwrap().contains(shown), "{row:?}");
        }
        // The recorded policy for every other malformed field is unchanged.
        for bad in [
            "# T\n\nType: build\nStatus: open\nOwner decision: maybe\n",
            "# T\n\nType: nonsense\nStatus: closed\n",
            "# T\n\nType: build\nBlocked by: x\nStatus: open\n",
        ] {
            std::fs::write(d.path().join("issues/06-odd.md"), bad).unwrap();
            assert!(
                snapshot_at(d.path().to_str().unwrap(), "map.md").is_err(),
                "{bad:?}"
            );
        }
    }
    #[test]
    fn source_growing_past_the_limit_after_preview_cannot_be_claimed() {
        let d = fixture();
        let big = big_ticket(d.path(), 6, "", 93_399);
        let preview = read(d.path());
        std::fs::write(&big, "x".repeat(200 * 1024)).unwrap();
        let before = std::fs::read(&big).unwrap();
        assert!(execute_sync(SourceOperation::Claim {
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            ticket: 6,
            revision: preview.revision,
            token: "late".into(),
        })
        .is_err());
        assert_eq!(std::fs::read(&big).unwrap(), before);
        assert!(read(d.path())
            .tickets
            .iter()
            .any(|t| t.number == 2 && t.dispatch_eligible()));
    }
    #[test]
    fn aggregate_source_budget_marks_later_tickets_unreadable() {
        let d = fixture();
        for n in 6..=40 {
            big_ticket(d.path(), n, "", MAX_FILE as usize - 16);
        }
        let snapshot = read(d.path());
        assert!(snapshot
            .tickets
            .iter()
            .any(|t| t.status == "unreadable" && t.reason.as_deref().unwrap().contains("budget")));
        assert!(snapshot
            .tickets
            .iter()
            .any(|t| t.number == 1 && t.dispatch_eligible()));
    }
    fn claim_op(d: &Path, ticket: u32, revision: String, token: &str) -> SourceOperation {
        SourceOperation::Claim {
            checkout: d.to_str().unwrap().into(),
            path: "map.md".into(),
            ticket,
            revision,
            token: token.into(),
        }
    }
    fn release_op(d: &Path, ticket: u32, token: &str) -> SourceOperation {
        SourceOperation::Release {
            checkout: d.to_str().unwrap().into(),
            path: "map.md".into(),
            ticket,
            token: token.into(),
        }
    }
    #[test]
    fn eligibility_reserves_claim_headroom_at_the_size_limit() {
        let d = fixture();
        let near = big_ticket(d.path(), 6, "", MAX_FILE as usize - 100);
        let edge = big_ticket(d.path(), 7, "", MAX_FILE as usize - 128);
        let snapshot = read(d.path());
        let by = |n| snapshot.tickets.iter().find(|t| t.number == n).unwrap();
        // A claim would push this write over the limit, so it is not offered.
        assert!(!by(6).dispatch_eligible());
        assert!(by(6).reason.as_deref().unwrap().contains("claim"));
        let before = std::fs::read(&near).unwrap();
        assert!(execute_sync(claim_op(d.path(), 6, snapshot.revision.clone(), "t")).is_err());
        assert_eq!(std::fs::read(&near).unwrap(), before);
        // At the headroom boundary even a maximum-length token still fits.
        assert!(by(7).dispatch_eligible());
        let token = "t".repeat(100);
        execute_sync(claim_op(d.path(), 7, snapshot.revision.clone(), &token)).unwrap();
        assert!(std::fs::metadata(&edge).unwrap().len() <= MAX_FILE);
    }
    #[test]
    fn a_held_claim_stays_releasable_after_the_ticket_grows() {
        let d = fixture();
        let file = d.path().join("issues/01-ticket.md");
        let original = std::fs::read(&file).unwrap();
        execute_sync(claim_op(d.path(), 1, read(d.path()).revision, "held")).unwrap();
        let mut grown = std::fs::read_to_string(&file).unwrap();
        grown.push_str(&"x".repeat(200 * 1024));
        std::fs::write(&file, &grown).unwrap();
        let row = &read(d.path()).tickets[0];
        assert!(row.is_unreadable(), "normal reads still refuse it");
        assert_eq!(row.claim.as_deref(), Some("held"));
        execute_sync(release_op(d.path(), 1, "held")).unwrap();
        let released = std::fs::read_to_string(&file).unwrap();
        assert!(released.contains("Status: open") && !released.contains("Drover claim: held"));
        assert!(released.len() < grown.len());
        assert!(released.len() > original.len());
        // Past the recovery ceiling the claim cannot be confirmed: say so, never succeed silently.
        execute_sync(claim_op(d.path(), 2, read(d.path()).revision, "huge")).unwrap();
        let file2 = d.path().join("issues/02-ticket.md");
        let mut huge = std::fs::read_to_string(&file2).unwrap();
        huge.push_str(&"x".repeat(2 * 1024 * 1024));
        std::fs::write(&file2, &huge).unwrap();
        assert!(execute_sync(release_op(d.path(), 2, "huge")).is_err());
        assert_eq!(std::fs::read_to_string(&file2).unwrap(), huge);
    }
    #[test]
    fn a_partly_committed_decision_completes_after_the_ticket_grows() {
        let d = fixture();
        let map = d.path().join("map.md");
        let original_map = std::fs::read_to_string(&map).unwrap();
        let op = SourceOperation::Resolve {
            location: read(d.path()).location,
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            ticket: 5,
            revision: read(d.path()).revision,
            request_id: "partial".into(),
            answer: "Use green".into(),
            held_claim: None,
        };
        execute_sync(op.clone()).unwrap();
        std::fs::write(&map, &original_map).unwrap();
        let file = d.path().join("issues/05-ticket.md");
        let mut grown = std::fs::read_to_string(&file).unwrap();
        grown.push_str(&"x".repeat(200 * 1024));
        std::fs::write(&file, &grown).unwrap();
        execute_sync(op).unwrap();
        assert!(std::fs::read_to_string(&map)
            .unwrap()
            .contains("drover-decision:5:partial:"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), grown);
    }
    fn run_on(s: &mut Store, ticket: u32) {
        let preview = preview(
            &s.data,
            &SourceRequest::Map {
                map_id: "m".into(),
                ticket,
            },
            &SourceOptions::default(),
            "demo",
        )
        .unwrap();
        s.create_source_run(&format!("claim-{ticket}"), &preview, "demo")
            .unwrap();
    }
    #[test]
    fn a_retired_number_returning_oversized_is_not_a_false_reconciliation() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        run_on(&mut s, 2);
        let file = d.path().join("issues/02-ticket.md");
        let original = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        std::fs::write(&file, format!("{original}{}", "x".repeat(200 * 1024))).unwrap();
        let map = s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert_eq!(map.unavailable, None);
        assert!(s.data.planning.reconciliations.is_empty());
        // The same ticket becoming readable again is still the same ticket.
        std::fs::write(&file, &original).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert!(s.data.planning.reconciliations.is_empty());
    }
    #[test]
    fn a_ticket_retired_while_unreadable_does_not_trigger_reconciliation_on_return() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        run_on(&mut s, 2);
        let file = d.path().join("issues/02-ticket.md");
        let original = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("{original}{}", "x".repeat(200 * 1024))).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        std::fs::remove_file(&file).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        std::fs::write(&file, &original).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert!(s.data.planning.reconciliations.is_empty());
    }
    #[test]
    fn a_bad_status_never_masks_another_malformed_field() {
        let d = fixture();
        std::fs::write(
            d.path().join("issues/06-bad.md"),
            "# Bad\n\nType: build\nStatus: closed\nOwner decision: maybe\n",
        )
        .unwrap();
        let error = snapshot_at(d.path().to_str().unwrap(), "map.md").unwrap_err();
        assert!(
            format!("{error:#}").contains("Owner decision must be yes or no"),
            "{error:#}"
        );
    }
    #[test]
    fn the_isolated_row_keeps_its_claim_and_the_echoed_status_is_bounded() {
        let d = fixture();
        let long = "x".repeat(500);
        std::fs::write(
            d.path().join("issues/06-bad.md"),
            format!("# Bad\n\nType: build\nStatus: {long}\nDrover claim: tok-6\n"),
        )
        .unwrap();
        let snapshot = read(d.path());
        let bad = snapshot.tickets.iter().find(|t| t.number == 6).unwrap();
        assert!(bad.is_unreadable());
        assert_eq!(bad.claim.as_deref(), Some("tok-6"));
        let reason = bad.reason.as_deref().unwrap();
        assert!(reason.contains(&"x".repeat(64)), "{reason}");
        assert!(!reason.contains(&"x".repeat(65)), "{reason}");
    }
    #[test]
    fn a_carried_claim_is_capped_and_read_only_from_the_header() {
        let d = fixture();
        let claim_of = |body: &str| {
            std::fs::write(d.path().join("issues/06-bad.md"), body).unwrap();
            let snapshot = read(d.path());
            let bad = snapshot.tickets.iter().find(|t| t.number == 6).unwrap();
            assert!(bad.is_unreadable(), "{bad:?}");
            bad.claim.clone()
        };
        let token = "t".repeat(100);
        assert_eq!(
            claim_of(&format!(
                "# Bad\n\nType: build\nStatus: bogus\nDrover claim: {token}\n"
            ))
            .as_deref(),
            Some(token.as_str()),
            "a token of the allowed size is carried"
        );
        let long = "t".repeat(101);
        assert_eq!(
            claim_of(&format!(
                "# Bad\n\nType: build\nStatus: bogus\nDrover claim: {long}\n"
            )),
            None,
            "a longer token is dropped, not shown"
        );
        assert_eq!(
            claim_of(
                "# Bad\n\nType: build\nStatus: bogus\n\n## Notes\nDrover claim: in-the-body\n"
            ),
            None,
            "a line after the first heading is prose, not the header"
        );
        assert_eq!(
            claim_of("# Bad\n\nType: build\nStatus: bogus\nDrover claim:\n"),
            None,
            "an empty token is no claim"
        );
        assert_eq!(
            claim_of("# Bad\n\nType: build\nStatus: bogus\nDrover claim:   \n"),
            None,
            "a blank token is no claim"
        );
        assert_eq!(
            claim_of("# Bad\n\nType: build\nStatus: bogus\nDrover claim: one\nDrover claim: two\n"),
            None,
            "a duplicated claim field is dropped, not guessed"
        );
    }
    #[test]
    fn a_title_that_merely_looks_like_the_placeholder_is_never_replaced() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        let file = d.path().join("issues/02-ticket.md");
        let original = std::fs::read_to_string(&file).unwrap();
        let lookalike = "# Ticket 2 (02-ticket.md) has an invalid status";
        std::fs::write(
            &file,
            original
                .replace("Status: open", "Status: closed")
                .replacen("# Ticket 2", lookalike, 1),
        )
        .unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        let row = |s: &Store| {
            let map = s.data.planning.maps.iter().find(|m| m.id == "m").unwrap();
            map.snapshot
                .as_ref()
                .unwrap()
                .tickets
                .iter()
                .find(|t| t.number == 2)
                .cloned()
                .unwrap()
        };
        let shown = row(&s);
        assert!(shown.is_unreadable());
        assert_eq!(shown.title, &lookalike[2..], "the file's own title stays");
        assert!(!shown.placeholder_title, "the marker is never persisted");
        // A row whose file gave no title does get the last one seen.
        std::fs::write(&file, "x".repeat(MAX_FILE as usize + 1)).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        let cut = row(&s);
        assert!(cut.is_unreadable());
        assert_eq!(cut.title, &lookalike[2..], "the last title read is carried");
        assert!(!cut.placeholder_title);
    }
    #[test]
    fn an_invalid_status_with_a_missing_or_oversized_title_still_fails_the_whole_map() {
        let d = fixture();
        for body in [
            "Type: build\nStatus: bogus\n".to_string(),
            format!("# {}\n\nType: build\nStatus: bogus\n", "t".repeat(501)),
        ] {
            std::fs::write(d.path().join("issues/06-bad.md"), body).unwrap();
            let error = snapshot_at(d.path().to_str().unwrap(), "map.md").unwrap_err();
            assert!(
                format!("{error:#}").contains("title"),
                "the title error is reported first: {error:#}"
            );
        }
    }
    #[test]
    fn a_title_read_from_the_file_is_not_replaced_by_the_stale_snapshot_title() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        let file = d.path().join("issues/02-ticket.md");
        let original = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, original.replace("Status: open", "Status: closed")).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        let renamed = text.replacen("# Ticket 2", "# A new heading", 1);
        assert_ne!(renamed, text);
        std::fs::write(&file, renamed).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        let map = s.data.planning.maps.iter().find(|m| m.id == "m").unwrap();
        let row = map
            .snapshot
            .as_ref()
            .unwrap()
            .tickets
            .iter()
            .find(|t| t.number == 2)
            .unwrap();
        assert!(row.is_unreadable());
        assert_eq!(row.title, "A new heading");
    }
    #[test]
    fn a_ticket_with_an_invalid_status_keeps_its_history_and_returns_cleanly() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        run_on(&mut s, 2);
        let file = d.path().join("issues/02-ticket.md");
        let original = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, original.replace("Status: open", "Status: closed")).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        let row = |s: &Store, n| {
            let map = s.data.planning.maps.iter().find(|m| m.id == "m").unwrap();
            map.snapshot
                .as_ref()
                .unwrap()
                .tickets
                .iter()
                .find(|t| t.number == n)
                .cloned()
                .unwrap()
        };
        // The row keeps the last title seen at its path, is unreadable and
        // dispatches nothing; the map is not marked unavailable for it.
        let bad = row(&s, 2);
        assert!(bad.is_unreadable() && !bad.dispatch_eligible());
        assert_eq!(bad.title, "Ticket 2");
        assert!(bad.reason.as_deref().unwrap().contains("\"closed\""));
        assert!(row(&s, 1).dispatch_eligible());
        assert!(s.data.planning.maps[0].unavailable.is_none());
        // Correcting the file returns the same ticket: no reconciliation.
        std::fs::write(&file, &original).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert!(row(&s, 2).dispatch_eligible());
        assert!(s.data.planning.reconciliations.is_empty());
    }
    #[test]
    fn aggregate_budget_is_a_hard_total_of_bytes_read() {
        let d = fixture();
        for n in 6..=45 {
            big_ticket(d.path(), n, "", MAX_FILE as usize - 16);
        }
        let snapshot = read(d.path());
        let mut total = std::fs::metadata(d.path().join("map.md")).unwrap().len();
        for t in snapshot.tickets.iter().filter(|t| t.status != "unreadable") {
            total += std::fs::metadata(d.path().join(&t.path)).unwrap().len();
        }
        assert!(total <= 4 * 1024 * 1024, "{total}");
        assert!(snapshot.tickets.iter().any(|t| t.status == "unreadable"));
    }
    #[test]
    fn utf8_file_over_the_limit_is_reported_as_too_large() {
        let d = fixture();
        let path = d.path().join("issues/06-wide.md");
        // Shift the multibyte characters so one of the paddings puts the
        // limit-plus-one cut inside a character.
        for shift in 0..3usize {
            let head = format!(
                "# Wide\n\nType: build\nStatus: open\n{}\n## Body\n",
                "y".repeat(shift)
            );
            let chars = (MAX_FILE as usize - head.len()) / 3 + 2;
            std::fs::write(&path, format!("{head}{}", "字".repeat(chars))).unwrap();
            assert!(std::fs::metadata(&path).unwrap().len() > MAX_FILE);
            let snapshot = read(d.path());
            let row = snapshot.tickets.iter().find(|t| t.number == 6).unwrap();
            assert_eq!(row.status, "unreadable");
            assert!(
                row.reason.as_deref().unwrap().contains("128 KiB"),
                "{shift}: {:?}",
                row.reason
            );
        }
    }
    #[test]
    fn unsafe_or_malformed_sources_still_fail_the_whole_map_beside_an_oversized_ticket() {
        use std::ffi::CString;
        type Make = Box<dyn Fn(&Path)>;
        let cases: [(&str, Make); 4] = [
            (
                "symlink",
                Box::new(|d| {
                    std::os::unix::fs::symlink(d.join("map.md"), d.join("issues/07-link.md"))
                        .unwrap()
                }),
            ),
            (
                "fifo",
                Box::new(|d| {
                    let c =
                        CString::new(d.join("issues/07-fifo.md").as_os_str().as_encoded_bytes())
                            .unwrap();
                    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
                }),
            ),
            (
                "malformed",
                Box::new(|d| {
                    std::fs::write(
                        d.join("issues/07-bad.md"),
                        "# Bad\n\nType: nonsense\nStatus: open\n",
                    )
                    .unwrap()
                }),
            ),
            (
                "missing blocker",
                Box::new(|d| {
                    std::fs::write(
                        d.join("issues/07-orphan.md"),
                        "# Orphan\n\nType: task\nStatus: open\nBlocked by: 99\n",
                    )
                    .unwrap()
                }),
            ),
        ];
        for (name, make) in cases {
            let d = fixture();
            let (mut s, source, _, _) = reuse_fixture(&d);
            big_ticket(d.path(), 6, "", 200 * 1024);
            make(d.path());
            let error = snapshot_at(d.path().to_str().unwrap(), "map.md");
            assert!(error.is_err(), "{name}");
            // The last valid snapshot stays, marked unavailable.
            let map = s.observe_map("m", &source, error).unwrap();
            assert!(map.unavailable.is_some(), "{name}");
            assert_eq!(map.snapshot.as_ref().unwrap().tickets.len(), 5, "{name}");
        }
    }
    #[test]
    fn a_resolved_ticket_cut_by_the_budget_reblocks_its_dependents() {
        let d = fixture();
        std::fs::write(
            d.path().join("issues/06-dep.md"),
            "# Dep\n\nType: task\nStatus: open\nBlocked by: 99\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("issues/99-done.md"),
            format!(
                "# Done\n\nType: task\nStatus: resolved\n\n{}",
                "x".repeat(30 * 1024)
            ),
        )
        .unwrap();
        assert!(read(d.path())
            .tickets
            .iter()
            .any(|t| t.number == 6 && t.dispatch_eligible()));
        for n in 10..=50 {
            big_ticket(d.path(), n, "", MAX_FILE as usize - 200);
        }
        let snapshot = read(d.path());
        let by = |n| snapshot.tickets.iter().find(|t| t.number == n).unwrap();
        assert_eq!(by(99).status, "unreadable");
        assert!(by(99).reason.as_deref().unwrap().contains("budget"));
        assert!(!by(6).dispatch_eligible());
        assert!(by(6)
            .reason
            .as_deref()
            .unwrap()
            .contains("unreadable ticket 99"));
    }
    #[test]
    fn oversized_files_are_not_read_and_do_not_use_the_budget() {
        let d = fixture();
        for n in 6..=100 {
            big_ticket(d.path(), n, "", 200 * 1024);
        }
        let snapshot = read(d.path());
        assert_eq!(
            snapshot
                .tickets
                .iter()
                .filter(|t| t.status == "unreadable")
                .count(),
            95
        );
        assert!(snapshot
            .tickets
            .iter()
            .all(|t| t.number > 5 || t.reason.as_deref().is_none_or(|r| !r.contains("budget"))));
    }
    #[test]
    fn a_ticket_replaced_after_going_unreadable_is_reconciled_not_rebound() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        run_on(&mut s, 2);
        let file = d.path().join("issues/02-ticket.md");
        let original = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("{original}{}", "x".repeat(200 * 1024))).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        std::fs::remove_file(&file).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        std::fs::write(&file, "# A different ticket\nType: task\nStatus: open\n").unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        let r = &s.data.planning.reconciliations["m"][&2];
        assert_eq!(r.old_title, "Ticket 2");
        assert_eq!(r.new_title, "A different ticket");
    }
    #[test]
    fn a_grown_claimed_ticket_keeps_its_claim_visible_for_the_attention_reminder() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        run_on(&mut s, 1);
        s.data.runs[0].exited_ms = Some(now_ms());
        let token = "claim-1";
        execute_sync(claim_op(d.path(), 1, read(d.path()).revision, token)).unwrap();
        let file = d.path().join("issues/01-ticket.md");
        let mut grown = std::fs::read_to_string(&file).unwrap();
        grown.push_str(&"x".repeat(200 * 1024));
        std::fs::write(&file, grown).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        let row = &s.data.planning.maps[0].snapshot.as_ref().unwrap().tickets[0];
        assert_eq!(row.claim.as_deref(), Some(token));
        assert!(!row.dispatch_eligible());
        assert!(row.reason.as_deref().unwrap().contains("unreadable"));
        assert!(crate::run_controls::claim_needs_attention(
            &s.data,
            &s.data.runs[0]
        ));
        // Releasing it still works and the reminder can then clear.
        execute_sync(release_op(d.path(), 1, token)).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert!(!crate::run_controls::claim_needs_attention(
            &s.data,
            &s.data.runs[0]
        ));
    }
    #[test]
    fn release_on_an_unreadable_ticket_that_never_held_the_claim_succeeds_plainly() {
        let d = fixture();
        big_ticket(d.path(), 6, "", 2 * 1024 * 1024);
        let before = std::fs::read(d.path().join("issues/06-big.md")).unwrap();
        execute_sync(release_op(d.path(), 6, "never")).unwrap();
        assert_eq!(
            std::fs::read(d.path().join("issues/06-big.md")).unwrap(),
            before
        );
    }
    #[test]
    fn source_writes_preserve_modes_and_reject_both_final_size_overflows() {
        let d = fixture();
        let ticket = d.path().join("issues/05-ticket.md");
        let map = d.path().join("map.md");
        let original_ticket = std::fs::read_to_string(&ticket).unwrap();
        let original_map = std::fs::read_to_string(&map).unwrap();
        for oversized_map in [false, true] {
            let (path, text) = if oversized_map {
                (&map, &original_map)
            } else {
                (&ticket, &original_ticket)
            };
            let padded = format!("{text}{}", "x".repeat(MAX_FILE as usize - text.len() - 8));
            std::fs::write(path, padded).unwrap();
            let before_ticket = std::fs::read(&ticket).unwrap();
            let before_map = std::fs::read(&map).unwrap();
            let op = SourceOperation::Resolve {
                location: read(d.path()).location,
                checkout: d.path().to_str().unwrap().into(),
                path: "map.md".into(),
                ticket: 5,
                revision: read(d.path()).revision,
                request_id: format!("size-{oversized_map}"),
                answer: "a sufficiently long answer".into(),
                held_claim: None,
            };
            assert!(execute_sync(op.clone())
                .unwrap_err()
                .to_string()
                .contains("128 KiB"));
            assert!(execute_sync(op).is_err());
            assert_eq!(std::fs::read(&ticket).unwrap(), before_ticket);
            assert_eq!(std::fs::read(&map).unwrap(), before_map);
            std::fs::write(&ticket, &original_ticket).unwrap();
            std::fs::write(&map, &original_map).unwrap();
        }
        let claim_file = d.path().join("issues/01-ticket.md");
        let original = std::fs::read_to_string(&claim_file).unwrap();
        std::fs::write(
            &claim_file,
            format!(
                "{original}{}",
                "x".repeat(MAX_FILE as usize - original.len() - 4)
            ),
        )
        .unwrap();
        let before = std::fs::read(&claim_file).unwrap();
        assert!(execute_sync(SourceOperation::Claim {
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            ticket: 1,
            revision: read(d.path()).revision,
            token: "size".into()
        })
        .is_err());
        assert_eq!(std::fs::read(&claim_file).unwrap(), before);
        std::fs::write(&claim_file, original).unwrap();
        for file in [&ticket, &map, &claim_file] {
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        execute_sync(SourceOperation::Claim {
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            ticket: 1,
            revision: read(d.path()).revision,
            token: "mode".into(),
        })
        .unwrap();
        execute_sync(SourceOperation::Release {
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            ticket: 1,
            token: "mode".into(),
        })
        .unwrap();
        let op = SourceOperation::Resolve {
            location: read(d.path()).location,
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            ticket: 5,
            revision: read(d.path()).revision,
            request_id: "mode".into(),
            answer: "Use green".into(),
            held_claim: None,
        };
        execute_sync(op.clone()).unwrap();
        execute_sync(op).unwrap();
        for file in [&ticket, &map, &claim_file] {
            assert_eq!(
                std::fs::metadata(file).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
    }
    #[tokio::test]
    async fn document_preflight_uses_text_content_and_defers_private_url_access_to_agent() {
        let d = fixture();
        for name in ["README", "NOTES.TXT", "proposal.MD"] {
            let path = d.path().join(name);
            std::fs::write(&path, "# Readable prose").unwrap();
            assert!(
                execute(SourceOperation::CheckDocument {
                    reference: DocumentReference::File {
                        host: "local".into(),
                        path: path.to_str().unwrap().into()
                    }
                })
                .await
                .unwrap()
                .readable
            );
        }
        // A connector-authenticated private URL must not be probed anonymously.
        let private = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        private.set_nonblocking(true).unwrap();
        let r = execute(SourceOperation::CheckDocument {
            reference: DocumentReference::Url {
                url: format!("http://{}/private-document", private.local_addr().unwrap()),
            },
        })
        .await
        .unwrap();
        assert!(!r.readable);
        assert_eq!(
            private.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        for url in ["ftp://example.com/a", "https://user:password@example.com/a"] {
            assert!(execute(SourceOperation::CheckDocument {
                reference: DocumentReference::Url { url: url.into() }
            })
            .await
            .is_err());
        }
    }
    #[test]
    fn map_metadata_frontier_and_source_safety() {
        let d = fixture();
        let s = read(d.path());
        assert_eq!(
            s.tickets
                .iter()
                .filter(|t| t.frontier())
                .map(|t| t.number)
                .collect::<Vec<_>>(),
            vec![1, 2, 5]
        );
        assert_eq!(
            s.tickets[2].reason.as_deref(),
            Some("blocked by unresolved tickets")
        );
        assert_eq!(s.tickets[4].reason.as_deref(), Some("needs owner decision"));
        assert!(snapshot_at(d.path().to_str().unwrap(), "../map.md").is_err());
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("map.md"), "# Other").unwrap();
        std::os::unix::fs::symlink(outside.path().join("map.md"), d.path().join("escape.md"))
            .unwrap();
        assert!(snapshot_at(d.path().to_str().unwrap(), "escape.md").is_err());
        std::fs::copy(
            d.path().join("issues/01-ticket.md"),
            d.path().join("issues/01-duplicate.md"),
        )
        .unwrap();
        assert!(snapshot_at(d.path().to_str().unwrap(), "map.md").is_err());
    }
    #[test]
    fn owner_decision_ticket_prompt_names_the_decision_and_forbids_answering() {
        let plain = map_dispatch_prompt("/m/map.md", 5, "issues/05-t.md", false);
        assert!(!plain.contains("owner decision"));
        let owner = map_dispatch_prompt("/m/map.md", 5, "issues/05-t.md", true);
        assert!(owner.contains("This ticket is an owner decision"));
        assert!(owner.contains("never resolve the ticket, edit its status or record its answer"));
        assert!(!owner.contains("Do not resolve the ticket until"));
        assert!(
            plain.ends_with("Do not resolve the ticket until its requested result is achieved.")
        );
        assert!(owner.contains("Record decision"));
        assert!(owner.contains("drover_ask_question"));
        for prompt in [&plain, &owner] {
            assert!(prompt.contains("the report-status skill, if available"));
            assert!(prompt.contains("the map's Notes"));
            assert!(prompt.contains("doing: ... | next: ... | blocked: ..."));
        }
    }
    #[test]
    fn owner_decision_ticket_dispatches_and_keeps_one_decision_item_until_recorded() {
        let d = fixture();
        let (mut store, source, _, _) = reuse_fixture(&d);
        let first = store.data.planning.maps[0].clone();
        let before = first.snapshot.unwrap();
        map_run(&mut store, 5, "run-1");
        let owner = before.tickets.iter().find(|t| t.number == 5).unwrap();
        assert!(owner.dispatch_eligible());
        let since = owner.decision_since_ms.unwrap();
        std::thread::sleep(std::time::Duration::from_millis(3));
        let claim = execute_sync(SourceOperation::Claim {
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            ticket: 5,
            revision: before.revision.clone(),
            token: "run-1".into(),
        })
        .unwrap();
        let claimed = claim.snapshot.unwrap();
        assert_eq!(claimed.tickets[4].status, "claimed");
        let after = store
            .observe_map("m", &source, Ok(read(d.path())))
            .unwrap()
            .snapshot
            .unwrap();
        let t = after.tickets.iter().find(|t| t.number == 5).unwrap();
        assert!(t.decision_pending());
        assert_eq!(t.decision_since_ms, Some(since));
        assert!(store.data.planning.maps[0].attention_since_ms.is_some());
        // The owner still records the decision on the claimed ticket.
        execute_sync(SourceOperation::Resolve {
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            location: after.location.clone(),
            ticket: 5,
            revision: after.revision.clone(),
            request_id: "decide-5".into(),
            answer: "Use green".into(),
            held_claim: Some("run-1".into()),
        })
        .unwrap();
        let done = store
            .observe_map("m", &source, Ok(read(d.path())))
            .unwrap()
            .snapshot
            .unwrap();
        let t = done.tickets.iter().find(|t| t.number == 5).unwrap();
        assert!(!t.decision_pending());
        assert_eq!(t.decision_since_ms, None);
    }
    #[test]
    fn every_agent_work_type_can_dispatch_but_only_frontier_can_record_decisions() {
        for kind in ["build", "task", "research", "prototype", "grilling"] {
            let dir = fixture();
            let path = dir.path().join("issues/01-ticket.md");
            for (extra, frontier, dispatch) in [
                ("", true, true),
                ("Owner decision: yes\n", true, true),
                ("Drover claim: external\n", false, false),
                ("Blocked by: 4\n", false, false),
            ] {
                std::fs::write(
                    &path,
                    format!("# Work\nType: {kind}\nStatus: open\n{extra}"),
                )
                .unwrap();
                let snapshot = read(dir.path());
                let ticket = &snapshot.tickets[0];
                assert_eq!(ticket.frontier(), frontier, "{kind}: {extra}");
                assert_eq!(ticket.dispatch_eligible(), dispatch, "{kind}: {extra}");
                let result = execute_sync(SourceOperation::Resolve {
                    checkout: dir.path().to_str().unwrap().into(),
                    path: "map.md".into(),
                    location: snapshot.location,
                    ticket: 1,
                    revision: snapshot.revision,
                    request_id: format!("{kind}-{frontier}-{dispatch}"),
                    answer: "Owner supplied the result".into(),
                    held_claim: None,
                });
                assert_eq!(result.is_ok(), frontier, "{kind}: {extra}");
                if !frontier {
                    assert!(!std::fs::read_to_string(&path)
                        .unwrap()
                        .contains("## Answer"));
                }
            }
        }
    }

    #[test]
    fn one_atomic_claim_wins_and_release_never_overwrites_external_claim() {
        let d = fixture();
        let revision = read(d.path()).revision;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let mut threads = vec![];
        for token in ["first", "second"] {
            let b = barrier.clone();
            let checkout = d.path().to_str().unwrap().to_owned();
            let revision = revision.clone();
            threads.push(std::thread::spawn(move || {
                b.wait();
                execute_sync(SourceOperation::Claim {
                    checkout,
                    path: "map.md".into(),
                    ticket: 1,
                    revision,
                    token: token.into(),
                })
                .is_ok()
            }));
        }
        barrier.wait();
        assert_eq!(
            threads
                .into_iter()
                .map(|t| t.join().unwrap())
                .filter(|ok| *ok)
                .count(),
            1
        );
        let current = read(d.path());
        let token = current.tickets[0].claim.clone().unwrap();
        let checkout = d.path().to_str().unwrap().to_owned();
        execute_sync(SourceOperation::Release {
            checkout: checkout.clone(),
            path: "map.md".into(),
            ticket: 1,
            token: "not-mine".into(),
        })
        .unwrap();
        assert_eq!(read(d.path()).tickets[0].status, "claimed");
        let file = d.path().join("issues/01-ticket.md");
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("\nExternal note survives.\n");
        std::fs::write(&file, text).unwrap();
        execute_sync(SourceOperation::Release {
            checkout: checkout.clone(),
            path: "map.md".into(),
            ticket: 1,
            token,
        })
        .unwrap();
        let text = std::fs::read_to_string(file).unwrap();
        assert!(
            text.contains("External note survives.")
                && text.contains("Drover claim: prose-example")
        );
        assert_eq!(read(d.path()).tickets[0].status, "open");
        assert!(execute_sync(SourceOperation::Claim {
            checkout,
            path: "map.md".into(),
            ticket: 4,
            revision: read(d.path()).revision,
            token: "ours".into()
        })
        .is_err());
    }
    #[test]
    fn stale_previews_and_owner_decision_retries_preserve_source() {
        let d = fixture();
        let old = read(d.path());
        std::fs::write(
            d.path().join("issues/02-ticket.md"),
            "# Edited\nType: task\nStatus: claimed\n",
        )
        .unwrap();
        let checkout = d.path().to_str().unwrap().to_owned();
        assert!(execute_sync(SourceOperation::Claim {
            checkout: checkout.clone(),
            path: "map.md".into(),
            ticket: 1,
            revision: old.revision,
            token: "claim".into()
        })
        .is_err());
        assert_eq!(read(d.path()).tickets[0].status, "open");
        let operation = SourceOperation::Resolve {
            location: read(d.path()).location,
            checkout: checkout.clone(),
            path: "map.md".into(),
            ticket: 5,
            revision: read(d.path()).revision,
            request_id: "decision".into(),
            answer: "Use the synthetic choice".into(),
            held_claim: None,
        };
        execute_sync(operation.clone()).unwrap();
        execute_sync(operation).unwrap();
        let text = std::fs::read_to_string(d.path().join("issues/05-ticket.md")).unwrap();
        assert_eq!(text.matches("Use the synthetic choice").count(), 1);
        assert_eq!(read(d.path()).tickets[4].status, "resolved");
    }
    #[test]
    fn unchanged_map_polls_do_not_rewrite_state() {
        let d = fixture();
        let state = d.path().join("state.json");
        let mut s = Store::open(&state).unwrap();
        let p = s.create_project("P").unwrap();
        let source = MapSource {
            host: "local".into(),
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            spoke_id: None,
            herdr_session: "demo".into(),
        };
        s.data.planning.maps.push(TrackedMap {
            id: "m".into(),
            project_id: p.id,
            source: source.clone(),
            default_workstream_id: None,
            snapshot: None,
            unavailable: None,
            last_checked_ms: 0,
            attention_since_ms: None,
            source_problem_since_ms: None,
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
            archive: None,
        });
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        let before = std::fs::metadata(&state).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert_eq!(
            std::fs::metadata(&state).unwrap().modified().unwrap(),
            before
        );
        s.planning_edit(|_| Ok(())).unwrap();
        assert_eq!(
            std::fs::metadata(&state).unwrap().modified().unwrap(),
            before
        );
    }

    #[test]
    fn temporarily_missing_ticket_recovers_after_restart_without_allowing_reuse() {
        let d = fixture();
        let state = d.path().join("state.json");
        let mut s = Store::open(&state).unwrap();
        let p = s.create_project("P").unwrap();
        let source = MapSource {
            host: "local".into(),
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            spoke_id: None,
            herdr_session: "demo".into(),
        };
        s.data.planning.maps.push(TrackedMap {
            id: "m".into(),
            project_id: p.id,
            source: source.clone(),
            default_workstream_id: None,
            snapshot: None,
            unavailable: None,
            last_checked_ms: 0,
            attention_since_ms: None,
            source_problem_since_ms: None,
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
            archive: None,
        });
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        let ticket = d.path().join("issues/02-ticket.md");
        let text = std::fs::read_to_string(&ticket).unwrap();
        std::fs::remove_file(&ticket).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        drop(s);
        let mut s = Store::open(&state).unwrap();
        std::fs::write(&ticket, &text).unwrap();
        let recovered = s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert_eq!(recovered.unavailable, None);
        assert_eq!(recovered.snapshot.unwrap().tickets.len(), 5);
        std::fs::remove_file(&ticket).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        std::fs::write(
            d.path().join("issues/02-new.md"),
            "# Replacement\nType: task\nStatus: open\n",
        )
        .unwrap();
        // The map source is authoritative: with nothing started against the old
        // ticket, the replacement refreshes without any manual release.
        let accepted = s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert_eq!(accepted.unavailable, None);
        assert!(accepted.retired_numbers.is_empty());
        assert_eq!(accepted.snapshot.unwrap().tickets[1].title, "Replacement");
        assert!(s.release_retired_ticket("m", 2, 1).is_err());
    }

    fn reuse_fixture(
        d: &tempfile::TempDir,
    ) -> (
        Store,
        MapSource,
        crate::state::Project,
        crate::state::Workstream,
    ) {
        let mut s = Store::open(d.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        s.configure_project(
            &p.id,
            Some("local".into()),
            [("local".into(), d.path().to_str().unwrap().into())].into(),
        )
        .unwrap();
        let source = MapSource {
            host: "local".into(),
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            spoke_id: None,
            herdr_session: "demo".into(),
        };
        s.data.planning.maps.push(TrackedMap {
            id: "m".into(),
            project_id: p.id.clone(),
            source: source.clone(),
            default_workstream_id: Some(w.id.clone()),
            snapshot: None,
            unavailable: None,
            last_checked_ms: 0,
            attention_since_ms: None,
            source_problem_since_ms: None,
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
            archive: None,
        });
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        (s, source, p, w)
    }
    /// Re-chart as the owner did: every ticket moves away (observed once), then
    /// new tickets arrive under the same numbers.
    fn rechart(d: &tempfile::TempDir, s: &mut Store, source: &MapSource) {
        for n in 1..=5 {
            std::fs::remove_file(d.path().join(format!("issues/{n:02}-ticket.md"))).unwrap();
        }
        s.observe_map("m", source, Ok(read(d.path()))).unwrap();
        for n in 1..=5 {
            std::fs::write(
                d.path().join(format!("issues/{n:02}-new.md")),
                format!("# Charted {n}\nType: task\nStatus: open\n"),
            )
            .unwrap();
        }
    }

    #[test]
    fn recharted_map_with_reused_numbers_refreshes_and_shows_the_new_frontier() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        rechart(&d, &mut s, &source);
        let map = s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert_eq!(map.unavailable, None, "the map source is authoritative");
        let snapshot = map.snapshot.unwrap();
        assert_eq!(snapshot.tickets[0].title, "Charted 1");
        assert_eq!(snapshot.tickets.iter().filter(|t| t.frontier()).count(), 5);
        // Nothing was started against the old tickets, so nothing stays reserved.
        assert!(map.retired_numbers.is_empty());
        assert!(s.data.planning.reconciliations.is_empty());
    }

    #[test]
    fn reused_number_with_a_run_is_reconciled_not_rebound_and_dispatch_stops_for_it_only() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        let preview = preview(
            &s.data,
            &SourceRequest::Map {
                map_id: "m".into(),
                ticket: 2,
            },
            &SourceOptions::default(),
            "demo",
        )
        .unwrap();
        let (run, _) = s.create_source_run("claim-2", &preview, "demo").unwrap();
        rechart(&d, &mut s, &source);
        let map = s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert_eq!(map.unavailable, None);
        assert_eq!(map.snapshot.as_ref().unwrap().tickets[1].title, "Charted 2");
        assert_eq!(map.retired_numbers.iter().copied().collect::<Vec<_>>(), [2]);
        let r = &s.data.planning.reconciliations["m"][&2];
        assert_eq!(r.old_title, "Ticket 2");
        assert_eq!(r.new_title, "Charted 2");
        assert_eq!(r.run_ids, std::slice::from_ref(&run.id));
        // History is kept and the run still names the old ticket.
        let kept = s.data.runs.iter().find(|r| r.id == run.id).unwrap();
        assert!(matches!(
            &kept.source_preview.as_ref().unwrap().source,
            RunSource::Map { ticket_path, .. } if ticket_path.contains("02-ticket")
        ));
        // Only the affected ticket is blocked from dispatch.
        let refused = super::preview(
            &s.data,
            &SourceRequest::Map {
                map_id: "m".into(),
                ticket: 2,
            },
            &SourceOptions::default(),
            "demo",
        );
        assert!(format!("{:#}", refused.unwrap_err()).contains("reconciliation"));
        super::preview(
            &s.data,
            &SourceRequest::Map {
                map_id: "m".into(),
                ticket: 1,
            },
            &SourceOptions::default(),
            "demo",
        )
        .unwrap();
        // The reconciliation survives repeated refreshes, then the owner releases it.
        let again = s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert_eq!(again.retired_numbers.len(), 1);
        s.release_retired_ticket("m", 2, 1).unwrap();
        assert!(s.data.planning.reconciliations["m"].is_empty());
        super::preview(
            &s.data,
            &SourceRequest::Map {
                map_id: "m".into(),
                ticket: 2,
            },
            &SourceOptions::default(),
            "demo",
        )
        .unwrap();
    }

    #[test]
    fn replacement_that_vanishes_and_returns_stays_reconciled_until_the_owner_accepts() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        let preview = preview(
            &s.data,
            &SourceRequest::Map {
                map_id: "m".into(),
                ticket: 2,
            },
            &SourceOptions::default(),
            "demo",
        )
        .unwrap();
        let (run, _) = s.create_source_run("claim-2", &preview, "demo").unwrap();
        rechart(&d, &mut s, &source);
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        let new_ticket = d.path().join("issues/02-new.md");
        let text = std::fs::read_to_string(&new_ticket).unwrap();
        std::fs::remove_file(&new_ticket).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        std::fs::write(&new_ticket, text).unwrap();
        let map = s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert!(
            map.retired_numbers.contains(&2),
            "the old ticket's history must not attach to the replacement without the owner"
        );
        assert_eq!(s.data.planning.reconciliations["m"][&2].run_ids[0], run.id);
        assert!(super::preview(
            &s.data,
            &SourceRequest::Map {
                map_id: "m".into(),
                ticket: 2
            },
            &SourceOptions::default(),
            "demo"
        )
        .is_err());
        assert!(s.release_retired_ticket("m", 2, 99).is_err());
        assert!(s.data.planning.reconciliations["m"].contains_key(&2));
        s.release_retired_ticket("m", 2, 1).unwrap();
        assert!(s.data.planning.reconciliations["m"].is_empty());
    }

    #[test]
    fn restored_original_ticket_clears_its_reconciliation() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        let preview = preview(
            &s.data,
            &SourceRequest::Map {
                map_id: "m".into(),
                ticket: 2,
            },
            &SourceOptions::default(),
            "demo",
        )
        .unwrap();
        s.create_source_run("claim-2", &preview, "demo").unwrap();
        rechart(&d, &mut s, &source);
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert!(!s.data.planning.reconciliations["m"].is_empty());
        std::fs::remove_file(d.path().join("issues/02-new.md")).unwrap();
        std::fs::write(
            d.path().join("issues/02-ticket.md"),
            "# Ticket 2\n\nType: task\nStatus: open\n",
        )
        .unwrap();
        let map = s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        // The restored file matches the retired identity only if it was retired
        // with it; here it was retired as "Ticket 2", so retirement lifts.
        assert!(map.retired_numbers.is_empty());
        assert!(s.data.planning.reconciliations["m"].is_empty());
    }

    #[test]
    fn stale_maps_preserve_last_valid_state_and_retired_numbers() {
        let d = fixture();
        let mut s = Store::open(d.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let source = MapSource {
            host: "local".into(),
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            spoke_id: None,
            herdr_session: "demo".into(),
        };
        s.data.planning.maps.push(TrackedMap {
            id: "m".into(),
            project_id: p.id,
            source: source.clone(),
            default_workstream_id: Some(w.id),
            snapshot: None,
            unavailable: None,
            last_checked_ms: 0,
            attention_since_ms: None,
            source_problem_since_ms: None,
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
            archive: None,
        });
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        s.observe_map("m", &source, Err(anyhow::anyhow!("unreadable")))
            .unwrap();
        assert_eq!(
            s.data.planning.maps[0]
                .snapshot
                .as_ref()
                .unwrap()
                .tickets
                .len(),
            5
        );
        assert!(s.data.planning.maps[0].unavailable.is_some());
        std::fs::remove_file(d.path().join("issues/02-ticket.md")).unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        std::fs::write(
            d.path().join("issues/02-new.md"),
            "# Replacement\nType: task\nStatus: open\n",
        )
        .unwrap();
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert_eq!(s.data.planning.maps[0].unavailable, None);
        assert_eq!(
            s.data.planning.maps[0].snapshot.as_ref().unwrap().tickets[1].title,
            "Replacement"
        );
    }
    #[test]
    fn seeded_intents_are_atomic_bound_and_restart_before_start_is_definitive() {
        let d = fixture();
        let path = d.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        s.configure_project(
            &p.id,
            Some("local".into()),
            [("local".into(), d.path().to_str().unwrap().into())].into(),
        )
        .unwrap();
        let source = MapSource {
            host: "local".into(),
            checkout: d.path().to_str().unwrap().into(),
            path: "map.md".into(),
            spoke_id: None,
            herdr_session: "demo".into(),
        };
        s.data.planning.maps.push(TrackedMap {
            id: "m".into(),
            project_id: p.id,
            source: source.clone(),
            default_workstream_id: Some(w.id),
            snapshot: None,
            unavailable: None,
            last_checked_ms: 0,
            attention_since_ms: None,
            source_problem_since_ms: None,
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
            archive: None,
        });
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        let expected = preview(
            &s.data,
            &SourceRequest::Map {
                map_id: "m".into(),
                ticket: 1,
            },
            &SourceOptions::default(),
            "demo",
        )
        .unwrap();
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(s.create_source_run("request", &expected, "demo").is_err());
        assert!(s.data.runs.is_empty());
        std::fs::remove_dir(path.with_extension("json.tmp")).unwrap();
        let (r, created) = s.create_source_run("request", &expected, "demo").unwrap();
        assert!(created);
        assert!(!s.create_source_run("request", &expected, "demo").unwrap().1);
        let mut changed = expected.clone();
        changed.options.cli = Some("codex".into());
        assert!(s.create_source_run("request", &changed, "demo").is_err());
        drop(s);
        let s = Store::open(path).unwrap();
        assert_eq!(s.data.runs[0].id, r.id);
        assert_eq!(s.data.runs[0].status, crate::state::RunStatus::Failed);
    }
    #[test]
    fn owner_source_prompt_keeps_mandatory_context_and_one_time_workflow_edits() {
        let dir = fixture();
        let (mut store, project, _) = decision_fixture(dir.path());
        let ws = store.create_workstream(&project, "Worker").unwrap();
        store
            .configure_project(
                &project,
                Some("local".into()),
                [("local".into(), dir.path().to_str().unwrap().into())].into(),
            )
            .unwrap();
        store.data.planning.maps[0].default_workstream_id = Some(ws.id);
        store.data.launch_defaults.instructions = "Saved launch defaults".into();
        let workflow = store
            .save_workflow(
                &project,
                None,
                crate::workflow::WorkflowFields {
                    name: "Review".into(),
                    instructions: "Saved workflow instructions".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        let request = SourceRequest::Map {
            map_id: "decision-map".into(),
            ticket: 1,
        };
        let baseline = preview(&store.data, &request, &SourceOptions::default(), "demo").unwrap();
        let mandatory = baseline.settings.prompt.clone();
        let mut options = SourceOptions {
            prompt: Some("Owner task once".into()),
            ..Default::default()
        };
        let plain = preview(&store.data, &request, &options, "demo").unwrap();
        assert_eq!(plain.settings.instructions, "Saved launch defaults");
        assert_eq!(
            plain.settings.prompt,
            format!("{mandatory}\n\nOwner task:\nOwner task once")
        );
        options.workflow_id = Some(workflow.id.clone());
        let inherited = preview(&store.data, &request, &options, "demo").unwrap();
        assert_eq!(
            inherited.settings.instructions,
            workflow.fields.instructions
        );
        assert!(inherited.settings.final_prompt.ends_with("Owner task once"));
        assert!(inherited
            .settings
            .final_prompt
            .contains("authoritative map"));
        options.instructions = Some("One-time replacement".into());
        let edited = preview(&store.data, &request, &options, "demo").unwrap();
        assert!(edited
            .settings
            .final_prompt
            .starts_with("One-time replacement\n\n"));
        assert!(!edited
            .settings
            .final_prompt
            .contains("Saved workflow instructions"));
        options.instructions = Some(String::new());
        options.prompt = Some(String::new());
        let cleared = preview(&store.data, &request, &options, "demo").unwrap();
        assert_eq!(cleared.settings.final_prompt, mandatory);
        assert_eq!(
            store.data.workflows[0], workflow,
            "one-time options never edit the template"
        );
        let mut tampered = edited.clone();
        tampered.options.prompt = Some("Later edit".into());
        assert!(store
            .create_source_run("stale-owner-preview", &tampered, "demo")
            .is_err());
        assert!(store.data.runs.is_empty());
        options.prompt = Some("x".repeat(16001));
        assert!(preview(&store.data, &request, &options, "demo").is_err());
    }

    #[test]
    fn accepted_wayfinder_receipt_survives_registry_changes_without_alias_guessing() {
        let d = fixture();
        let (mut store, project, _) = decision_fixture(d.path());
        let workstream = store.create_workstream(&project, "Worker").unwrap();
        store
            .configure_project(
                &project,
                Some("local".into()),
                [("local".into(), d.path().to_str().unwrap().into())].into(),
            )
            .unwrap();
        store.data.planning.maps[0].default_workstream_id = Some(workstream.id);
        let expected = preview(
            &store.data,
            &SourceRequest::Map {
                map_id: "decision-map".into(),
                ticket: 1,
            },
            &SourceOptions::default(),
            "demo",
        )
        .unwrap();
        let (run, _) = store
            .create_source_run("accepted-command", &expected, "demo")
            .unwrap();
        let receipt = |store: &Store, selector: &str| {
            store
                .accepted_wayfinder("accepted-command", selector, 1)
                .unwrap()
                .unwrap()
                .id
                .clone()
        };
        assert_eq!(receipt(&store, "map.md"), run.id);
        let mut other = store.data.planning.maps[0].clone();
        other.id = "other-map".into();
        store.data.planning.maps.push(other);
        assert!(store
            .accepted_wayfinder("accepted-command", "map.md", 1)
            .is_err());
        assert_eq!(receipt(&store, "decision-map"), run.id);
        // Renamed aliases and a now-unusable source must not hide a stable receipt.
        store.data.planning.maps[0].source.path = "renamed.md".into();
        store.data.planning.maps[0].snapshot = None;
        store.data.planning.maps[0].unavailable = Some("source host unavailable".into());
        assert_eq!(receipt(&store, "decision-map"), run.id);
        // The old alias now names the other map; never treat it as historical proof.
        assert!(store
            .accepted_wayfinder("accepted-command", "map.md", 1)
            .is_err());
        store.data.planning.maps.clear();
        assert!(resolve_command_map(&store.data, "decision-map").is_err());
        store.save().unwrap();
        drop(store);
        let mut store = Store::open(d.path().join("state.json")).unwrap();
        let before = serde_json::to_vec(&store.data).unwrap();
        assert_eq!(receipt(&store, "decision-map"), run.id);
        assert!(store
            .accepted_wayfinder("accepted-command", "decision-map", 2)
            .is_err());
        assert!(store
            .accepted_wayfinder("accepted-command", "other-map", 1)
            .is_err());
        assert!(store
            .accepted_wayfinder("accepted-command", "Synthetic plan", 1)
            .is_err());
        assert!(store
            .accepted_wayfinder("new-command", "decision-map", 1)
            .unwrap()
            .is_none());
        assert_eq!(serde_json::to_vec(&store.data).unwrap(), before);
        assert_eq!(store.data.runs.len(), 1);
        store.data.runs[0].source_preview.as_mut().unwrap().request = SourceRequest::Document {
            attachment_id: "different-source".into(),
        };
        assert!(store
            .accepted_wayfinder("accepted-command", "decision-map", 1)
            .is_err());
        store.data.runs[0].source_preview = None;
        assert!(store
            .accepted_wayfinder("accepted-command", "decision-map", 1)
            .is_err());
    }
    #[tokio::test]
    async fn source_and_document_fifo_checks_do_not_block() {
        use std::ffi::CString;
        let d = fixture();
        let fifo = d.path().join("fifo.md");
        let c = CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let start = std::time::Instant::now();
        assert!(execute(SourceOperation::CheckDocument {
            reference: DocumentReference::File {
                host: "local".into(),
                path: fifo.to_str().unwrap().into()
            }
        })
        .await
        .is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        std::fs::rename(fifo, d.path().join("issues/07-fifo.md")).unwrap();
        assert!(snapshot_at(d.path().to_str().unwrap(), "map.md").is_err());
    }
    #[test]
    fn source_alias_retarget_requires_explicit_registration_update() {
        let d = fixture();
        let other = d.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::create_dir(other.join("issues")).unwrap();
        std::fs::write(other.join("map.md"), "# Different source\n").unwrap();
        std::os::unix::fs::symlink(d.path().join("map.md"), d.path().join("alias.md")).unwrap();
        let mut store = Store::open(d.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        store
            .configure_project(
                &p.id,
                Some("local".into()),
                [("local".into(), d.path().to_str().unwrap().into())].into(),
            )
            .unwrap();
        let registration = MapSource {
            host: "local".into(),
            checkout: d.path().to_str().unwrap().into(),
            path: "alias.md".into(),
            spoke_id: None,
            herdr_session: "demo".into(),
        };
        store.data.planning.maps.push(TrackedMap {
            id: "m".into(),
            project_id: p.id,
            source: registration.clone(),
            default_workstream_id: Some(w.id),
            snapshot: None,
            unavailable: None,
            last_checked_ms: 0,
            attention_since_ms: None,
            source_problem_since_ms: None,
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
            archive: None,
        });
        store
            .observe_map(
                "m",
                &registration,
                Ok(snapshot_at(&registration.checkout, "alias.md").unwrap()),
            )
            .unwrap();
        let preview = preview(
            &store.data,
            &SourceRequest::Map {
                map_id: "m".into(),
                ticket: 1,
            },
            &SourceOptions::default(),
            "demo",
        )
        .unwrap();
        if let RunSource::Map { source, .. } = &preview.source {
            assert_eq!(source.path, "map.md");
            assert!(preview
                .settings
                .prompt
                .contains(&d.path().join("map.md").to_string_lossy().to_string()));
        } else {
            panic!("wrong source")
        }
        std::fs::remove_file(d.path().join("alias.md")).unwrap();
        std::os::unix::fs::symlink(other.join("map.md"), d.path().join("alias.md")).unwrap();
        store
            .observe_map(
                "m",
                &registration,
                Ok(snapshot_at(&registration.checkout, "alias.md").unwrap()),
            )
            .unwrap();
        assert!(store.data.planning.maps[0]
            .unavailable
            .as_ref()
            .unwrap()
            .contains("another location"));
        assert_eq!(
            store.data.planning.maps[0].snapshot.as_ref().unwrap().title,
            "Synthetic plan"
        );
    }

    fn map_run(s: &mut Store, ticket: u32, id: &str) -> crate::state::Run {
        let preview = preview(
            &s.data,
            &SourceRequest::Map {
                map_id: "m".into(),
                ticket,
            },
            &SourceOptions::default(),
            "demo",
        )
        .unwrap();
        s.create_source_run(id, &preview, "demo").unwrap().0
    }
    fn finish(s: &mut Store, run: &str, claimed: bool) {
        s.update_run(run, |r| {
            r.status = crate::state::RunStatus::Failed;
            r.exited_ms = Some(1);
            if claimed {
                r.source_stage = Some(SourceStage::Claimed);
            }
        })
        .unwrap();
    }

    #[test]
    fn lifecycle_preview_counts_and_binds_confirmation_to_the_registration_revision() {
        let d = fixture();
        let (mut s, _, _, _) = reuse_fixture(&d);
        let run = map_run(&mut s, 2, "claim-2");
        finish(&mut s, &run.id, true);
        let preview = s
            .data
            .map_lifecycle_preview("m", MapAction::Archive)
            .unwrap();
        assert_eq!(
            (preview.runs, preview.claims, preview.claims_released),
            (1, 1, 0)
        );
        assert!(preview.blockers.is_empty());
        assert_eq!(preview.notice, MAP_LIFECYCLE_NOTICE);
        assert!(preview.source_path.ends_with("map.md"));
        let detach = s
            .data
            .map_lifecycle_preview("m", MapAction::Detach)
            .unwrap();
        assert_eq!(detach.claims_released, 1);
        s.data.planning.maps[0].registration_revision += 1;
        let error = s
            .apply_map_lifecycle("m", MapAction::Archive, preview.registration_revision)
            .unwrap_err();
        assert!(error.to_string().contains("preview again"), "{error}");
        assert!(s.data.planning.maps[0].archive.is_none());
        let fresh = s
            .data
            .map_lifecycle_preview("m", MapAction::Archive)
            .unwrap();
        s.apply_map_lifecycle("m", MapAction::Archive, fresh.registration_revision)
            .unwrap();
        assert!(s.data.planning.maps[0].archive.is_some());
    }

    #[test]
    fn a_live_linked_run_blocks_archive_and_detach_until_it_finishes() {
        let d = fixture();
        let (mut s, _, _, _) = reuse_fixture(&d);
        let run = map_run(&mut s, 2, "claim-2");
        for action in [MapAction::Archive, MapAction::Detach] {
            let preview = s.data.map_lifecycle_preview("m", action).unwrap();
            assert_eq!(preview.blockers.len(), 1);
            assert_eq!(preview.blockers[0].run_id, run.id);
            let error = s
                .apply_map_lifecycle("m", action, preview.registration_revision)
                .unwrap_err();
            assert!(error.to_string().contains("blocked"), "{error}");
        }
        assert!(s.data.planning.maps[0].archive.is_none());
        finish(&mut s, &run.id, true);
        let preview = s
            .data
            .map_lifecycle_preview("m", MapAction::Archive)
            .unwrap();
        s.apply_map_lifecycle("m", MapAction::Archive, preview.registration_revision)
            .unwrap();
    }

    #[test]
    fn archive_freezes_the_map_and_restore_unfreezes_it_keeping_everything() {
        let d = fixture();
        let (mut s, source, _, _) = reuse_fixture(&d);
        let run = map_run(&mut s, 2, "claim-2");
        finish(&mut s, &run.id, true);
        let before = s.data.planning.maps[0].clone();
        s.apply_map_lifecycle("m", MapAction::Archive, 1).unwrap();
        let archived = &s.data.planning.maps[0];
        assert_eq!(archived.snapshot, before.snapshot);
        assert_eq!(archived.retired_numbers, before.retired_numbers);
        assert_eq!(s.data.runs.len(), 1);
        assert!(
            !s.data.runs[0].claim_abandoned,
            "archive leaves claims in place"
        );
        let refused = super::preview(
            &s.data,
            &SourceRequest::Map {
                map_id: "m".into(),
                ticket: 1,
            },
            &SourceOptions::default(),
            "demo",
        )
        .unwrap_err();
        assert!(refused.to_string().contains("archived"), "{refused}");
        let refresh = s.observe_map("m", &source, Ok(read(d.path()))).unwrap_err();
        assert!(refresh.to_string().contains("archived"), "{refresh}");
        assert!(s.apply_map_lifecycle("m", MapAction::Archive, 1).is_err());
        s.apply_map_lifecycle("m", MapAction::Restore, 1).unwrap();
        assert!(s.data.planning.maps[0].archive.is_none());
        s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert!(s.apply_map_lifecycle("m", MapAction::Restore, 1).is_err());
    }

    #[test]
    fn detach_keeps_history_releases_finished_claims_and_never_reads_the_source() {
        let d = fixture();
        let (mut s, _, _, _) = reuse_fixture(&d);
        let run = map_run(&mut s, 2, "claim-2");
        finish(&mut s, &run.id, true);
        let files: Vec<_> = std::fs::read_dir(d.path().join("issues"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .chain([d.path().join("map.md")])
            .map(|p| (std::fs::read(&p).unwrap(), p))
            .collect();
        // A missing source cannot block the action: it is never consulted.
        std::fs::remove_dir_all(d.path().join("issues")).unwrap();
        s.data.planning.maps[0].unavailable = Some("source host unavailable".into());
        assert!(s.data.runs[0].source_release_pending());
        s.apply_map_lifecycle("m", MapAction::Detach, 1).unwrap();
        assert!(s.data.planning.maps.is_empty());
        assert_eq!(s.data.planning.detached["m"].title, "Synthetic plan");
        assert_eq!(s.data.runs.len(), 1, "runs are history");
        assert!(s.data.runs[0].claim_abandoned);
        assert!(!s.data.runs[0].source_release_pending());
        assert!(s.data.runs[0].source_preview.is_some());
        let map_md = files.iter().find(|(_, p)| p.ends_with("map.md")).unwrap();
        assert_eq!(
            std::fs::read(&map_md.1).unwrap(),
            map_md.0,
            "source untouched"
        );
        assert!(s
            .data
            .map_lifecycle_preview("m", MapAction::Detach)
            .is_err());
    }

    #[test]
    fn detach_is_refused_while_an_owner_decision_is_unsettled() {
        let d = fixture();
        let (mut s, _, _, _) = reuse_fixture(&d);
        let map = s.data.planning.maps[0].clone();
        let revision = map.snapshot.as_ref().unwrap().revision.clone();
        let record = DecisionRecord::new(
            &map.id,
            5,
            DecisionAuthority::for_map(&map).unwrap(),
            revision,
            "Synthetic choice",
        );
        s.prepare_decision("decision-1", record).unwrap();
        s.data
            .planning
            .decisions
            .get_mut("decision-1")
            .unwrap()
            .phase = DecisionPhase::Uncertain;
        for action in [MapAction::Detach, MapAction::Archive] {
            let preview = s.data.map_lifecycle_preview("m", action).unwrap();
            assert_eq!(preview.blockers.len(), 1, "{action:?}");
            assert!(s
                .apply_map_lifecycle("m", action, preview.registration_revision)
                .is_err());
            assert_eq!(s.data.planning.maps.len(), 1);
            assert!(s.data.planning.maps[0].archive.is_none());
        }
    }
}

#[cfg(test)]
mod auto_close_evidence_tests {
    use super::*;
    #[test]
    fn answer_evidence_ignores_examples_and_binds_review_and_content() {
        for body in [
            "",
            "## Answer\n",
            "## Answer\n<!-- not an answer -->\n",
            "## Answer\n## Comments\nLater text\n",
            "```md\n## Answer\nFake result\n```\n",
            "````md\n```\n## Answer\nFake result\n````\n",
            "    ## Answer\n    Fake result\n",
            "<!--\n## Answer\nFake result\n-->\n",
            "<pre>\n## Answer\nFake result\n</pre>\n",
            "<div>\n## Answer\nFake result\n</div>\n",
        ] {
            assert!(
                !answer_present(body),
                "Examples/empty sections are not evidence: {body:?}"
            );
        }
        for body in [
            "## Answer\nVerified result\n",
            "## Answer ##\n\n```json\n{}\n```\n",
            "## Answer\n    Verified code result\n",
        ] {
            assert!(
                answer_present(body),
                "Substantive Answer should count: {body:?}"
            );
        }
        let text = "# Synthetic ticket\nType: build\nStatus: resolved\nReview before close: yes\n\n## Answer\nVerified result\n";
        let parsed = parse_ticket(1, "issues/01-synthetic.md".into(), text).unwrap();
        assert!(parsed.has_answer && parsed.review_before_close);
        assert!(parsed.content_hash.starts_with("sha256:"));
        let changed = parse_ticket(
            1,
            parsed.path.clone(),
            &text.replace("Verified result", "Changed verified result"),
        )
        .unwrap();
        assert_ne!(parsed.content_hash, changed.content_hash);
        assert!(parse_ticket(
            1,
            parsed.path,
            &text.replace("Review before close: yes", "Review before close: maybe")
        )
        .is_err());
    }
}

#[cfg(test)]
mod durability_tests {
    use super::*;
    #[test]
    fn a_failed_directory_sync_after_a_ticket_rename_says_the_change_landed() {
        let dir = tempfile::tempdir().unwrap();
        let ticket = dir.path().join("01-demo.md");
        std::fs::write(&ticket, "# Demo\nStatus: open\n").unwrap();
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            let error = replace(&ticket, "# Demo\nStatus: claimed\n").unwrap_err();
            assert!(
                error.downcast_ref::<crate::ChangeLanded>().is_some(),
                "{error:#}"
            );
            assert!(format!("{error:#}").contains("landed"));
        }
        assert_eq!(
            std::fs::read_to_string(&ticket).unwrap(),
            "# Demo\nStatus: claimed\n",
            "the new status really is on disk"
        );
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EINVAL);
            replace(&ticket, "# Demo\nStatus: open\n").unwrap();
        }
    }
    #[test]
    fn state_directory_creation_reports_a_landed_directory_on_real_sync_errors() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join(".drover-planning");
        let _fault = crate::DirectorySyncFault::inject(libc::EIO);
        let error = ensure_state_directory(&state).unwrap_err();
        assert!(error.downcast_ref::<crate::ChangeLanded>().is_some());
        assert!(state.is_dir());
    }
}
