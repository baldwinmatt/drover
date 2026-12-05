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

const MAX_FILE: u64 = 64 * 1024;
const MAX_TICKETS: usize = 128;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanningData {
    pub maps: Vec<TrackedMap>,
    pub project_workstreams: BTreeMap<String, String>,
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
    pub retired_numbers: BTreeSet<u32>,
    /// Identity evidence for new retirements; old number-only records stay reserved.
    #[serde(default)]
    pub retired_tickets: BTreeMap<u32, (String, String)>,
    #[serde(default)]
    pub location_binding: Option<String>,
    #[serde(default)]
    pub registration_revision: u64,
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
}
impl MapTicket {
    pub fn frontier(&self) -> bool {
        self.status == "open" && self.reason.is_none() && !self.owner_decision
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceRequest {
    Map { map_id: String, ticket: u32 },
    Document { attachment_id: String },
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
    },
    CheckDocument {
        reference: DocumentReference,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceReply {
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
fn read_text(path: &Path) -> Result<String> {
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .context("source is not readable")?;
    ensure!(f.metadata()?.is_file(), "source must be a regular file");
    let mut text = String::new();
    Read::by_ref(&mut f)
        .take(MAX_FILE + 1)
        .read_to_string(&mut text)
        .context("source must be UTF-8 text")?;
    ensure!(text.len() as u64 <= MAX_FILE, "source exceeds 64 KiB");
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
    let hash = ring::digest::digest(&ring::digest::SHA256, bytes);
    format!(
        "sha256:{}",
        hash.as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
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
    ensure!(
        matches!(status, "open" | "claimed" | "resolved"),
        "invalid ticket status"
    );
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
    Ok(MapTicket {
        number,
        title: title(text)?,
        path,
        kind: kind.into(),
        status: status.into(),
        blockers,
        owner_decision: owner == "yes",
        claim: metadata(text, "Drover claim:")?.map(str::to_owned),
        reason: None,
        decision_since_ms: None,
    })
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
        let text = read_text(&p).with_context(|| format!("reading ticket {name}"))?;
        revision.extend_from_slice(name.as_bytes());
        revision.extend_from_slice(text.as_bytes());
        tickets.push(
            parse_ticket(
                number,
                p.strip_prefix(&root)?.to_string_lossy().into(),
                &text,
            )
            .with_context(|| format!("parsing ticket {name}"))?,
        );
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
        t.reason = if t.status != "open" {
            Some(t.status.clone())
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
        Ok(()) => crate::sync_parent(path)?,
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
            crate::sync_parent(&ignore)?;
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
        "updated source exceeds 64 KiB"
    );
    Ok(())
}
fn replace(path: &Path, text: &str) -> Result<()> {
    validate_size(text)?;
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
        File::open(path.parent().unwrap())?.sync_all()?;
        Ok(())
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
        | SourceOperation::Resolve { checkout, path, .. } => (checkout, path),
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
            artifact_detection: None,
            artifact_path: None,
            snapshot: Some(snapshot_at(checkout, path)?),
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
        SourceOperation::ReadMap { .. } => {}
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
            ensure!(t.frontier(), "ticket is not an unclaimed frontier ticket");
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
                    crate::sync_parent(&cancelled)?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
            let Some(t) = current.tickets.iter().find(|t| t.number == *ticket) else {
                return Ok(SourceReply {
                    artifact_path: None,
                    artifact_detection: None,
                    snapshot: Some(current),
                    readable: true,
                });
            };
            if t.status == "claimed" && t.claim.as_deref() == Some(token) {
                let file = Path::new(checkout).join(&t.path);
                replace(&file, &status_text(&read_text(&file)?, "open", None)?)?;
            }
        }
        SourceOperation::Resolve {
            ticket,
            revision,
            request_id,
            answer,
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
            let text = read_text(&file)?;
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
                        t.owner_decision
                            && t.status == "open"
                            && t.blockers.iter().all(|n| current
                                .tickets
                                .iter()
                                .any(|t| t.number == *n && t.status == "resolved")),
                        "ticket is not waiting for an owner decision"
                    );
                    ensure!(
                        !trimmed_answer.is_empty() && answer.chars().count() <= 4000,
                        "decision answer must contain 1 to 4000 characters"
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
                        t.title.replace('[', "\\[").replace(']', "\\]"),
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
                validate_size(updated_ticket.as_deref().unwrap_or(&text))?;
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
                    crate::sync_parent(&cancelled)?;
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
                    artifact_detection: None,
                    artifact_path: None,
                    snapshot: None,
                    readable: false,
                });
            }
        }
        return Ok(SourceReply {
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
        .context("choose an execution host")?;
    ensure!(
        host == "local" || data.hosts.iter().any(|h| h.id == host),
        "unknown execution host"
    );
    let cwd = project
        .checkouts
        .get(&host)
        .context("project checkout is missing on the selected host")?
        .clone();
    let cli = options.cli.clone().unwrap_or_else(|| "claude".into());
    crate::workflow::supported_cli(&cli)?;
    if let Some(model) = options.model.as_deref().filter(|m| !m.is_empty()) {
        crate::workflow::validate_model(&cli, model)?;
    }
    let instructions = options
        .instructions
        .clone()
        .unwrap_or_default()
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
        agent_kind: options.agent_kind.unwrap_or_default(),
        workstream_id: ws.into(),
        workflow_id: String::new(),
        workflow_revision: 0,
        workflow_name: label.into(),
        host,
        cwd,
        cli,
        model: options.model.clone().filter(|m| !m.is_empty()),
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
impl Store {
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
            let map = data
                .planning
                .maps
                .iter_mut()
                .find(|m| m.id == id)
                .context("unknown map")?;
            ensure!(
                map.registration_revision == registration_revision,
                "map registration changed; review the retired ticket again"
            );
            ensure!(
                map.retired_numbers.remove(&number),
                "ticket number is not retired"
            );
            map.retired_tickets.remove(&number);
            Ok(map.clone())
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
            ensure!(
                &m.source == expected_source,
                "map registration changed during refresh"
            );
            match result {
                Ok(mut next) => {
                    if m.location_binding.as_ref().is_some_and(|bound| bound != &next.location) {
                        m.unavailable = Some(format!("authoritative source resolved to another location ({}); the original location remains pinned. Choose the new checkout-relative source path to explicitly update its registration", next.location));
                        return Ok(m.clone());
                    }
                    m.location_binding = Some(next.location.clone());
                    let reused: Vec<_> = next.tickets.iter().filter(|t| {
                        m.retired_numbers.contains(&t.number)
                            && m.retired_tickets.get(&t.number)
                                != Some(&(t.path.clone(), t.title.clone()))
                    }).map(|t| t.number.to_string()).collect();
                    if !reused.is_empty() {
                        m.unavailable = Some(format!("retired ticket numbers were reused: {}", reused.join(", ")));
                        return Ok(m.clone());
                    }
                    for t in &next.tickets {
                        m.retired_numbers.remove(&t.number);
                        m.retired_tickets.remove(&t.number);
                    }
                    if let Some(old) = &m.snapshot {
                        for t in &old.tickets {
                            if !next.tickets.iter().any(|n| n.number == t.number) {
                                m.retired_numbers.insert(t.number);
                                m.retired_tickets.insert(t.number, (t.path.clone(), t.title.clone()));
                            }
                        }
                        for t in &mut next.tickets {
                            if t.owner_decision && t.status == "open" && t.reason.as_deref() == Some("needs owner decision") {
                                t.decision_since_ms = old
                                    .tickets
                                    .iter()
                                    .find(|o| {
                                        o.number == t.number
                                            && o.owner_decision
                                            && o.status == "open"
                                            && o.reason.as_deref() == Some("needs owner decision")
                                    })
                                    .and_then(|o| o.decision_since_ms)
                                    .or(Some(now_ms()));
                            }
                        }
                    } else {
                        for t in &mut next.tickets {
                            if t.owner_decision && t.status == "open" && t.reason.as_deref() == Some("needs owner decision") {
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
                    m.snapshot = Some(next);
                    m.unavailable = None;
                }
                Err(e) => m.unavailable = Some(format!("{e:#}")),
            }
            Ok(m.clone())
        })
    }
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
pub(crate) fn preview_settings(
    data: &StateData,
    request: &SourceRequest,
    options: &SourceOptions,
    local_session: &str,
) -> Result<SourcePreview> {
    let (project, ws, host, source, prompt, label) = match request {
        SourceRequest::Map { map_id, ticket } => {
            let m = data
                .planning
                .maps
                .iter()
                .find(|m| &m.id == map_id)
                .context("unknown map")?;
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
            ensure!(t.frontier(), "ticket is not an unclaimed frontier ticket");
            let ws = options
                .workstream_id
                .clone()
                .or_else(|| m.default_workstream_id.clone())
                .context("choose a destination workstream before dispatching")?;
            let path = snapshot.location.clone();
            let mut canonical_source = m.source.clone();
            canonical_source.checkout = snapshot.checkout.clone();
            canonical_source.path = Path::new(&snapshot.location)
                .strip_prefix(&snapshot.checkout)?
                .to_string_lossy()
                .into_owned();
            let prompt = format!("Invoke the Wayfinder skill for the authoritative map {path} and exact ticket {ticket:02} ({}). Identify the ticket by number if its filename or title has changed. This Drover dispatch has already claimed that ticket; do not choose another ticket or acquire another claim. If no separately installed Wayfinder skill is available, follow this built-in Wayfinder procedure rather than stopping: read the exact ticket and linked source decisions, carry out only its demo outcome and scope, verify the result, and report back through Drover. Read that exact ticket and the map's linked decisions, work within its scope, and leave unrelated or externally claimed work intact. Use the Drover skill through the run-scoped MCP tools: report progress with drover_report_status, report artifacts with stable report IDs, and ask structured owner questions with drover_ask_question. Never treat an unknown launch or delivery as permission to repeat it. Do not resolve the ticket until its requested result is achieved.", t.path);
            (
                m.project_id.clone(),
                ws,
                Some(m.source.host.clone()),
                RunSource::Map {
                    map_id: map_id.clone(),
                    ticket: *ticket,
                    ticket_path: t.path.clone(),
                    revision: snapshot.revision.clone(),
                    source: canonical_source,
                    registration: Box::new(m.source.clone()),
                },
                prompt,
                "Map dispatch",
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
            ensure!(
                artifact.group == crate::artifacts::ArtifactGroup::Doc,
                "select an artifact in Docs to start a document run"
            );
            let reference = match &artifact.identity {
                crate::artifacts::ArtifactIdentity::File { host, path }
                | crate::artifacts::ArtifactIdentity::UnresolvedFile { host, path } => {
                    DocumentReference::File {
                        host: host.clone(),
                        path: path.clone(),
                    }
                }
                crate::artifacts::ArtifactIdentity::Url { url } => {
                    DocumentReference::Url { url: url.clone() }
                }
                _ => bail!("pull requests are not document launch sources"),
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
            let prompt = format!("Read the document at {display}. If it supports comment threads, read the open threads you can access and weigh their feedback against the prose. Give the owner a short TL;DR of the document and flag unresolved comments that materially affect its interpretation. Then wait for further instructions. This is a Drover document session: use drover_report_status with the exact prefix Ready for instructions: followed by your TL;DR, then call drover_ask_question to ask the owner what to do next. If reading fails, report with the prefix Couldn't read document: followed by the reason and ask for help. Do not copy full document or comment contents into status reports.");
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
    let mut settings = seed_settings(data, &project, &ws, options, host.as_deref(), prompt, label)?;
    if let RunSource::Map { source, .. } = &source {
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
            answer: "Old refusal".into()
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
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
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
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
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
            assert_eq!(crate::filesystem_workers_in_flight(), 0);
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
            };
            assert!(execute_sync(op.clone())
                .unwrap_err()
                .to_string()
                .contains("64 KiB"));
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
            vec![1, 2]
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
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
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
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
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
        let refused = s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert!(refused.unavailable.unwrap().contains("2"));
        assert!(s.release_retired_ticket("m", 2, 99).is_err());
        assert!(s.data.planning.maps[0].retired_numbers.contains(&2));
        s.release_retired_ticket("m", 2, 1).unwrap();
        let accepted = s.observe_map("m", &source, Ok(read(d.path()))).unwrap();
        assert_eq!(accepted.unavailable, None);
        assert_eq!(accepted.snapshot.unwrap().tickets[1].title, "Replacement");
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
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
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
        assert!(s.data.planning.maps[0]
            .unavailable
            .as_ref()
            .unwrap()
            .contains("retired"));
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
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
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
            retired_numbers: Default::default(),
            retired_tickets: Default::default(),
            location_binding: None,
            registration_revision: 1,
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
}
