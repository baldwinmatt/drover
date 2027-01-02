//! Workstream-only presentation of the authoritative ledger. The disposable
//! index retains only validated IDs, bounded display labels and the validated
//! parts of status reports, never other record text.
use crate::ledger::LedgerEvent;
use crate::state::StatusParts;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Seek};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

const DAY_MS: u64 = 86_400_000;
const MAX_RECORD: usize = 1 << 20;
const PAGE_ENTRIES: usize = 100;
const PAGE_BYTES: usize = 256 << 10;
const SUMMARY_LINKS: usize = 8;
const SNAPSHOTS: usize = 4;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HistoryStatus {
    Ready,
    Missing,
    Incomplete,
    Unavailable,
    Changed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkstreamHistory {
    pub status: HistoryStatus,
    pub message: Option<String>,
    pub entries: Vec<HistoryEntry>,
    pub current_cursor: Option<String>,
    pub next_cursor: Option<String>,
    pub report_day: Option<u64>,
    pub reset_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: String,
    pub at_ms: u64,
    pub label: String,
    pub report_cursor: Option<String>,
    pub report_count: Option<usize>,
    pub report_day: Option<u64>,
    pub run_ids: BTreeSet<String>,
    pub artifact_ids: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_parts: Option<Box<StatusParts>>,
}

#[derive(Clone)]
pub struct Source {
    pub path: PathBuf,
    pub project_id: String,
    pub workstream_id: String,
    pub deleted: Arc<BTreeSet<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    inode: u64,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl Stamp {
    fn of(m: &std::fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            inode: m.ino(),
            length: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
}
struct Snapshot {
    source: Source,
    stamp: Stamp,
    fingerprint: ring::digest::Digest,
    token: String,
    db: Connection,
    incomplete: bool,
}
#[derive(Debug, Serialize, Deserialize)]
struct Cursor {
    snapshot: String,
    project: String,
    workstream: String,
    report_day: Option<u64>,
    offset: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Scan,
    Indexed,
    Prefix,
}
#[derive(Default)]
struct Observer {
    #[cfg(test)]
    hook: Option<Box<dyn FnMut(Phase) + Send>>,
}
impl Observer {
    fn at(&mut self, _phase: Phase) {
        #[cfg(test)]
        if let Some(hook) = &mut self.hook {
            hook(_phase);
        }
    }
}

/// At most four disposable snapshots, each with a 2 MiB SQLite pager cache.
/// Access belongs on a blocking worker; only the small response is sent back.
#[derive(Default)]
pub struct Reader {
    snapshots: VecDeque<Snapshot>,
    observer: Observer,
    #[cfg(test)]
    scans: usize,
    #[cfg(test)]
    scan_hook: Option<Box<dyn Fn() + Send>>,
}
impl Reader {
    #[cfg(test)]
    pub(crate) fn on_scan_for_test(&mut self, hook: impl Fn() + Send + 'static) {
        self.scan_hook = Some(Box::new(hook));
    }
    pub fn page(
        &mut self,
        source: Source,
        cursor: Option<&str>,
        report_day: Option<u64>,
    ) -> WorkstreamHistory {
        if report_day.is_some_and(|day| day > i64::MAX as u64 / DAY_MS) {
            return changed(report_day);
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true).custom_flags(libc::O_NONBLOCK);
        let mut file=match options.open(&source.path) {
            Ok(file)=>file,
            Err(e) if e.kind()==std::io::ErrorKind::NotFound => return status(HistoryStatus::Missing,"History is unavailable because the ledger is missing. Current workstream state is still available.",report_day),
            Err(_)=>return unavailable(report_day),
        };
        let metadata = match file.metadata() {
            Ok(m) if m.is_file() => m,
            _ => return unavailable(report_day),
        };
        let stamp = Stamp::of(&metadata);
        let parsed = match cursor {
            Some(value) => match (value.len() <= 1024)
                .then(|| serde_json::from_str::<Cursor>(value))
                .transpose()
            {
                Ok(Some(cursor))
                    if cursor.project == source.project_id
                        && cursor.workstream == source.workstream_id
                        && cursor.report_day == report_day
                        && cursor.offset <= i64::MAX as usize =>
                {
                    Some(cursor)
                }
                _ => return changed(report_day),
            },
            None => None,
        };
        let found = self.snapshots.iter().position(|s| {
            s.source.path == source.path
                && s.source.project_id == source.project_id
                && s.source.workstream_id == source.workstream_id
                && Arc::ptr_eq(&s.source.deleted, &source.deleted)
                && (parsed.is_some() || s.stamp == stamp)
                && parsed.as_ref().is_none_or(|c| c.snapshot == s.token)
        });
        let cached = if let Some(index) = found {
            let mut snapshot = self.snapshots.remove(index).unwrap();
            match snapshot.accept_append(&mut file, &stamp, &mut self.observer) {
                Ok(true) => Some(snapshot),
                Ok(false) if parsed.is_none() => None,
                Ok(false) => return changed(report_day),
                // A failed observation is not evidence that the prefix was
                // deleted. Keep the cursor/cache for the next page retry.
                Err(_) => {
                    self.snapshots.push_front(snapshot);
                    return unavailable(report_day);
                }
            }
        } else {
            None
        };
        let snapshot = if let Some(snapshot) = cached {
            snapshot
        } else {
            if parsed.is_some() {
                return changed(report_day);
            }
            #[cfg(test)]
            {
                self.scans += 1;
                if let Some(hook) = &self.scan_hook {
                    hook();
                }
            }
            match build(source, file, stamp, &mut self.observer) {
                Ok(Some(snapshot)) => snapshot,
                Ok(None) => return changed(report_day),
                Err(_) => return unavailable(report_day),
            }
        };
        let result = snapshot
            .page(parsed.as_ref().map_or(0, |c| c.offset), report_day)
            .unwrap_or_else(|_| unavailable(report_day));
        self.snapshots.push_front(snapshot);
        self.snapshots.truncate(SNAPSHOTS);
        result
    }
}

fn status(kind: HistoryStatus, message: &str, report_day: Option<u64>) -> WorkstreamHistory {
    WorkstreamHistory {
        status: kind,
        message: Some(message.into()),
        entries: vec![],
        current_cursor: None,
        next_cursor: None,
        report_day,
        reset_required: false,
    }
}
fn unavailable(day: Option<u64>) -> WorkstreamHistory {
    status(
        HistoryStatus::Unavailable,
        "History could not be read. Current workstream state is still available.",
        day,
    )
}
fn changed(day: Option<u64>) -> WorkstreamHistory {
    let mut value = status(
        HistoryStatus::Changed,
        "History changed or this page expired. Reload the latest history to continue.",
        day,
    );
    value.reset_required = true;
    value
}

/// Bounded record decoding retains earlier valid lines even with a torn UTF-8 tail.
fn record(reader: &mut impl BufRead) -> std::io::Result<Option<(Vec<u8>, bool)>> {
    let mut bytes = vec![];
    let mut oversized = false;
    let mut consumed = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(consumed.then_some((bytes, oversized)));
        }
        let length = available
            .iter()
            .position(|b| *b == b'\n')
            .map_or(available.len(), |i| i + 1);
        let done = available[length - 1] == b'\n';
        if !oversized && bytes.len() + length <= MAX_RECORD {
            bytes.extend_from_slice(&available[..length]);
        } else {
            oversized = true;
            bytes.clear();
        }
        reader.consume(length);
        consumed = true;
        if done {
            return Ok(Some((bytes, oversized)));
        }
    }
}
fn id_valid(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}
/// Hash raw bytes while scanning, retaining no private source text in the index.
struct Fingerprinted<R> {
    inner: R,
    hash: ring::digest::Context,
}
impl<R> Fingerprinted<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hash: ring::digest::Context::new(&ring::digest::SHA256),
        }
    }
}
impl<R: Read> Read for Fingerprinted<R> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(bytes)?;
        self.hash.update(&bytes[..count]);
        Ok(count)
    }
}

fn build(
    source: Source,
    mut file: std::fs::File,
    stamp: Stamp,
    observer: &mut Observer,
) -> anyhow::Result<Option<Snapshot>> {
    file.rewind()?;
    // SQLite's empty filename creates a private delete-on-close temporary DB.
    // Disk spill is enabled, and mapping/page memory are explicitly bounded.
    let mut db = Connection::open("")?;
    db.execute_batch("PRAGMA temp_store=FILE; PRAGMA cache_size=-2048; PRAGMA mmap_size=0; PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;
      CREATE TABLE events(id TEXT PRIMARY KEY,at_ms INTEGER NOT NULL,position INTEGER NOT NULL,label TEXT NOT NULL,report INTEGER NOT NULL,day INTEGER NOT NULL,run_id TEXT,artifact_id TEXT,parts TEXT);")?;
    let mut incomplete = false;
    let fingerprint;
    let transaction = db.transaction()?;
    {
        let mut insert = transaction
            .prepare("INSERT OR IGNORE INTO events VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)")?;
        let mut reader = BufReader::new(Fingerprinted::new((&file).take(stamp.length)));
        let mut position = 0i64;
        while let Some((line, oversized)) = record(&mut reader)? {
            observer.at(Phase::Scan);
            position = position
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("ledger has too many records"))?;
            if oversized {
                incomplete = true;
                continue;
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            // Parse as an event first; only a non-event line is checked for a
            // tombstone, which is expected and not an incomplete read.
            let event: LedgerEvent = match serde_json::from_slice(&line) {
                Ok(e) => e,
                Err(_) => {
                    if crate::ledger::tombstone_of(&line).is_none() {
                        incomplete = true;
                    }
                    continue;
                }
            };
            // Filter before retaining any metadata in the disposable projection.
            if event.project_id.as_deref() != Some(source.project_id.as_str())
                || event.workstream_id.as_deref() != Some(source.workstream_id.as_str())
                || source.deleted.contains(&event.id)
            {
                continue;
            }
            let Ok(at) = i64::try_from(event.at_ms) else {
                incomplete = true;
                continue;
            };
            if !id_valid(&event.id)
                || event.run_id.as_ref().is_some_and(|id| !id_valid(id))
                || event.artifact_id.as_ref().is_some_and(|id| !id_valid(id))
            {
                incomplete = true;
                continue;
            }
            let report = matches!(
                event.kind.as_str(),
                "status_reported" | "artifact_reported" | "push_reported"
            );
            let name: String = event
                .run_name
                .as_deref()
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .take(120)
                .collect();
            let label = if name.trim().is_empty() {
                label(&event).into()
            } else {
                format!("{} · {}", name.trim(), label(&event))
            };
            // The ledger is a file anyone with the account can edit: parts
            // that are not what the hub would have written are left out.
            let parts = StatusParts::cleaned(event.status_parts)
                .ok()
                .flatten()
                .map(|parts| serde_json::to_string(&parts))
                .transpose()?;
            insert.execute(params![
                event.id,
                at,
                position,
                label,
                report,
                event.at_ms / DAY_MS,
                event.run_id,
                event.artifact_id,
                parts
            ])?;
        }
        fingerprint = reader.into_inner().hash.finish();
    }
    transaction.commit()?;
    db.execute_batch("CREATE INDEX report_order ON events(report,day,at_ms DESC,position DESC);
      CREATE TABLE timeline(id TEXT PRIMARY KEY,at_ms INTEGER,position INTEGER,label TEXT,day INTEGER,count INTEGER,run_id TEXT,artifact_id TEXT,parts TEXT);
      INSERT INTO timeline SELECT id,at_ms,position,label,NULL,NULL,run_id,artifact_id,NULL FROM events WHERE report=0;
      INSERT INTO timeline SELECT 'reports:'||day,at_ms,position,'Reports',day,total,run_id,artifact_id,NULL FROM
        (SELECT *,count(*) OVER(PARTITION BY day) AS total,row_number() OVER(PARTITION BY day ORDER BY at_ms DESC,position DESC) AS latest FROM events WHERE report=1) WHERE latest=1;
      CREATE INDEX timeline_order ON timeline(at_ms DESC,position DESC);")?;
    observer.at(Phase::Indexed);
    let mut snapshot = Snapshot {
        source,
        stamp,
        fingerprint,
        token: crate::random_hex(16),
        db,
        incomplete,
    };
    let current = Stamp::of(&file.metadata()?);
    // The source may keep growing throughout scanning/index construction.
    // Verify the captured prefix rather than requiring a quiet end-of-file.
    if !snapshot.accept_append(&mut file, &current, observer)? {
        return Ok(None);
    }
    Ok(Some(snapshot))
}
impl Snapshot {
    /// Observe identity and monotonic length, without demanding that unrelated
    /// appends stop between descriptor and path observations.
    fn observe(&self, file: &std::fs::File, floor: &Stamp) -> anyhow::Result<Option<Stamp>> {
        let descriptor = file.metadata()?;
        let path = std::fs::metadata(&self.source.path)?;
        let descriptor = Stamp::of(&descriptor);
        if !path.is_file()
            || descriptor.dev != self.stamp.dev
            || descriptor.inode != self.stamp.inode
            || path.dev() != self.stamp.dev
            || path.ino() != self.stamp.inode
            || descriptor.length < floor.length
            || path.len() < descriptor.length
        {
            return Ok(None);
        }
        Ok(Some(Stamp::of(&path)))
    }
    /// Read only the immutable captured prefix. Growth never changes the read
    /// boundary or causes an unbounded chase toward the writer's current EOF.
    fn prefix_matches(
        &self,
        file: &mut std::fs::File,
        observer: &mut Observer,
    ) -> anyhow::Result<bool> {
        file.rewind()?;
        let mut prefix = Fingerprinted::new(file.take(self.stamp.length));
        let bytes = std::io::copy(&mut prefix, &mut std::io::sink())?;
        observer.at(Phase::Prefix);
        Ok(
            bytes == self.stamp.length
                && prefix.hash.finish().as_ref() == self.fingerprint.as_ref(),
        )
    }
    /// A cursor keeps its immutable prefix across concurrent appends. File-wide
    /// timestamps are cache hints, never proof that the captured prefix changed.
    fn accept_append(
        &mut self,
        file: &mut std::fs::File,
        current: &Stamp,
        observer: &mut Observer,
    ) -> anyhow::Result<bool> {
        if current.dev != self.stamp.dev
            || current.inode != self.stamp.inode
            || current.length < self.stamp.length
        {
            return Ok(false);
        }
        let Some(observed) = self.observe(file, current)? else {
            return Ok(false);
        };
        if !self.prefix_matches(file, observer)? {
            return Ok(false);
        }
        let Some(after) = self.observe(file, &observed)? else {
            return Ok(false);
        };
        // Metadata can remain identical across same-size rewrites (notably
        // Linux overlay filesystems). Always verify twice, even on a cache hit:
        // the second bounded pass catches a rewrite behind the first reader.
        // No metadata signature is ever memoized as proof of unchanged bytes.
        if !self.prefix_matches(file, observer)? {
            return Ok(false);
        }
        let Some(latest) = self.observe(file, &after)? else {
            return Ok(false);
        };
        if latest != after && latest.length == after.length {
            anyhow::bail!("prefix observation changed without growth; retry this cursor");
        }
        Ok(true)
    }
    fn cursor(&self, report_day: Option<u64>, offset: usize) -> anyhow::Result<String> {
        Ok(serde_json::to_string(&Cursor {
            snapshot: self.token.clone(),
            project: self.source.project_id.clone(),
            workstream: self.source.workstream_id.clone(),
            report_day,
            offset,
        })?)
    }
    fn links(&self, day: u64, column: &str) -> anyhow::Result<BTreeSet<String>> {
        let sql=format!("SELECT DISTINCT {column} FROM events WHERE report=1 AND day=?1 AND {column} IS NOT NULL ORDER BY {column} LIMIT {SUMMARY_LINKS}");
        let mut statement = self.db.prepare(&sql)?;
        let rows = statement.query_map([day], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    fn page(&self, offset: usize, report_day: Option<u64>) -> anyhow::Result<WorkstreamHistory> {
        let (sql,day)=match report_day {
            Some(day)=>("SELECT id,at_ms,position,label,NULL,NULL,run_id,artifact_id,parts FROM events WHERE report=1 AND day=?1 ORDER BY at_ms DESC,position DESC LIMIT ?2 OFFSET ?3",day),
            None=>("SELECT id,at_ms,position,label,day,count,run_id,artifact_id,parts FROM timeline WHERE ?1>=0 ORDER BY at_ms DESC,position DESC LIMIT ?2 OFFSET ?3",0),
        };
        let mut statement = self.db.prepare(sql)?;
        let rows = statement.query_map(params![day, PAGE_ENTRIES + 1, offset], |row| {
            let day: Option<u64> = row.get(4)?;
            Ok(HistoryEntry {
                id: row.get(0)?,
                at_ms: row.get(1)?,
                label: row.get(3)?,
                report_cursor: None,
                report_count: row.get(5)?,
                report_day: day,
                run_ids: row.get::<_, Option<String>>(6)?.into_iter().collect(),
                artifact_ids: row.get::<_, Option<String>>(7)?.into_iter().collect(),
                status_parts: row
                    .get::<_, Option<String>>(8)?
                    .and_then(|parts| serde_json::from_str(&parts).ok()),
            })
        })?;
        let mut entries = vec![];
        let mut bytes = 4096usize;
        let mut more = false;
        for row in rows {
            let mut entry = row?;
            if entries.len() == PAGE_ENTRIES {
                more = true;
                break;
            }
            if let Some(day) = entry.report_day {
                entry.report_cursor = Some(self.cursor(Some(day), 0)?);
                entry.run_ids = self.links(day, "run_id")?;
                entry.artifact_ids = self.links(day, "artifact_id")?;
            }
            let size = serde_json::to_vec(&entry)?.len();
            if bytes + size > PAGE_BYTES {
                more = true;
                break;
            }
            bytes += size;
            entries.push(entry);
        }
        let next_cursor = if more {
            Some(self.cursor(report_day, offset + entries.len())?)
        } else {
            None
        };
        Ok(WorkstreamHistory {status:if self.incomplete{HistoryStatus::Incomplete}else{HistoryStatus::Ready},message:self.incomplete.then(||"Some ledger entries could not be read. Showing the complete readable history entries.".into()),entries,current_cursor:Some(self.cursor(report_day, offset)?),next_cursor,report_day,reset_required:false})
    }
}

/// Blocking convenience for projection regressions.
#[cfg(test)]
pub fn read(
    path: &Path,
    deleted: &BTreeSet<String>,
    project_id: &str,
    workstream_id: &str,
) -> WorkstreamHistory {
    Reader::default().page(
        Source {
            path: path.into(),
            deleted: Arc::new(deleted.clone()),
            project_id: project_id.into(),
            workstream_id: workstream_id.into(),
        },
        None,
        None,
    )
}

/// Never render arbitrary outcome, reference, or actor text from the ledger.
fn label(event: &LedgerEvent) -> &'static str {
    match event.kind.as_str() {
        "workstream_created" => "Workstream created",
        "run_launched" => "Run launched",
        "run_resumed" => "Conversation resumed",
        "run_continuation" => match event.outcome.as_deref() {
            Some("resume") => "Resume requested",
            _ => "New conversation confirmed",
        },
        "run_adopted" => "Run adopted",
        "project_archived" => "Project archived",
        "project_restored" => "Project restored",
        "workstream_archived" => "Workstream archived",
        "workstream_restored" => "Workstream restored",
        "run_deleted" => "Run deleted",
        "workstream_deleted" => "Workstream deleted",
        "project_deleted" => "Project deleted",
        "run_control" => "Agent control outcome",
        "auto_close" => match event.outcome.as_deref() {
            Some("grace") => "Auto-close grace started",
            Some("keptopen") => "Auto-close cancelled: kept open",
            Some("closing") => "Auto-close requested",
            Some("closed") => "Auto-close confirmed",
            Some("uncertain") => "Auto-close outcome needs reconciliation",
            _ => "Auto-close skipped or cancelled",
        },
        "exited_approval_dismissed" => "Exited native request dismissed",
        "agent_exited" => "Agent exited",
        "run_archived" => "Run archived",
        "run_restored" => "Run restored",
        "run_named" => "Run name or kind changed",
        "run_outcome" => match event.outcome.as_deref() {
            Some("running") => "Run is running",
            Some("failed") => "Run failed to launch",
            Some("unknown") => "Run outcome is unknown",
            _ => "Run outcome changed",
        },
        "status_reported" => "Agent status reported",
        "artifact_reported" => "Artifact reported",
        "push_reported" => "Push reported",
        "run_moved" => "Run moved into this workstream",
        "question_asked" => "Agent question asked",
        "question_dismissed" => "Question dismissed",
        "question_withdrawn" => "Question withdrawn by the agent",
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
        "input_uncertainty_acknowledged" => "Uncertain input acknowledged by owner",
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

    fn project(
        events: Vec<LedgerEvent>,
        deleted: &BTreeSet<String>,
        project_id: &str,
        workstream_id: &str,
    ) -> Vec<HistoryEntry> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        std::fs::write(
            &path,
            events
                .into_iter()
                .map(|e| serde_json::to_string(&e).unwrap() + "\n")
                .collect::<String>(),
        )
        .unwrap();
        read(&path, deleted, project_id, workstream_id).entries
    }
    fn event(id: &str, kind: &str, at_ms: u64) -> LedgerEvent {
        LedgerEvent {
            auto_close: None,
            run_name: None,
            agent_kind: None,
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
            status_parts: None,
        }
    }

    #[test]
    fn report_details_carry_status_parts_and_drop_ones_the_hub_would_not_write() {
        let parts = |doing: String| {
            Some(Box::new(StatusParts {
                doing: Some(doing),
                ..Default::default()
            }))
        };
        let mut good = event("good", "status_reported", 2);
        good.status_parts = parts("tests".into());
        let mut oversized = event("oversized", "status_reported", 1);
        oversized.status_parts = parts("x".repeat(PAGE_BYTES));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        let lines = [good, oversized]
            .map(|e| serde_json::to_string(&e).unwrap() + "\n")
            .concat();
        std::fs::write(&path, lines).unwrap();
        let source = Source {
            path,
            deleted: Default::default(),
            project_id: "p".into(),
            workstream_id: "w".into(),
        };
        let mut reader = Reader::default();
        let grouped = reader.page(source.clone(), None, None).entries;
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].status_parts, None);
        let details = reader.page(source, None, Some(0)).entries;
        let doing: Vec<_> = details
            .into_iter()
            .map(|e| e.status_parts.and_then(|p| p.doing))
            .collect();
        assert_eq!(doing, [Some("tests".into()), None]);
    }

    #[test]
    fn oversized_run_name_cannot_block_history_pagination() {
        let mut row = event("launch", "run_launched", 1);
        row.run_name = Some(format!("\u{001b}{}", "x".repeat(PAGE_BYTES)));
        let entries = project(vec![row], &BTreeSet::new(), "p", "w");
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].label.chars().any(char::is_control));
        assert!(entries[0].label.ends_with("Run launched"));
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
    fn a_tombstone_is_not_an_incomplete_read_but_a_bad_line_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        let line = serde_json::to_string(&event("kept", "run_adopted", 1)).unwrap();
        let gone = serde_json::to_string(&event("gone", "run_adopted", 2)).unwrap();
        let tombstone = serde_json::to_string(&crate::ledger::Tombstone {
            deleted: "gone".into(),
            at_ms: 3,
        })
        .unwrap();
        std::fs::write(&path, format!("{line}\n{gone}\n{tombstone}\n")).unwrap();
        let deleted = BTreeSet::from(["gone".to_string()]);
        let history = read(&path, &deleted, "p", "w");
        assert_eq!(history.status, HistoryStatus::Ready);
        assert_eq!(history.entries.len(), 1);
        std::fs::write(&path, format!("{line}\n{tombstone}\nnot json\n")).unwrap();
        let history = read(&path, &deleted, "p", "w");
        assert_eq!(history.status, HistoryStatus::Incomplete);
        assert_eq!(history.entries.len(), 1);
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

    #[test]
    fn torn_utf8_tail_keeps_complete_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        let mut bytes = serde_json::to_vec(&event("complete", "run_adopted", 1)).unwrap();
        bytes.extend_from_slice(b"\n{\"unfinished\":\"\xf0\x9f");
        std::fs::write(&path, bytes).unwrap();
        let history = read(&path, &BTreeSet::new(), "p", "w");
        assert_eq!(history.status, HistoryStatus::Incomplete);
        assert_eq!(history.entries.len(), 1);
        assert_eq!(history.entries[0].label, "Run adopted");
    }

    fn source(path: &Path, ws: &str) -> Source {
        Source {
            path: path.into(),
            project_id: "p".into(),
            workstream_id: ws.into(),
            deleted: Arc::new(BTreeSet::new()),
        }
    }

    fn write_events(path: &Path, events: impl IntoIterator<Item = LedgerEvent>) {
        use std::io::Write;
        let mut file = std::fs::File::create(path).unwrap();
        for event in events {
            serde_json::to_writer(&mut file, &event).unwrap();
            file.write_all(b"\n").unwrap();
        }
    }

    #[test]
    fn large_history_pages_counts_links_and_unchanged_cache_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        let ordinary = (0..450).map(|i| event(&format!("event{i}"), "question_asked", i));
        let reports = (0..350).map(|i| {
            let mut e = event(&format!("report{i}"), "status_reported", DAY_MS + i);
            e.run_id = Some(format!("run{i}"));
            e.artifact_id = Some(format!("artifact{i}"));
            e
        });
        let unrelated = (0..2000).map(|i| {
            let mut e = event(&format!("unrelated{i}"), "run_launched", i);
            e.workstream_id = Some("other".into());
            e.reference = Some("PRIVATE".repeat(500));
            e
        });
        write_events(&path, ordinary.chain(reports).chain(unrelated));
        let source = source(&path, "w");
        let mut reader = Reader::default();
        let mut cursor = None;
        let mut ids = BTreeSet::new();
        let mut day = None;
        loop {
            let page = reader.page(source.clone(), cursor.as_deref(), None);
            assert_eq!(page.status, HistoryStatus::Ready);
            assert!(page.entries.len() <= PAGE_ENTRIES);
            assert!(serde_json::to_vec(&page).unwrap().len() <= PAGE_BYTES);
            for entry in &page.entries {
                assert!(ids.insert(entry.id.clone()), "duplicate page entry");
                if let Some(value) = entry.report_day {
                    day = Some(value);
                    assert_eq!(entry.report_count, Some(350));
                    assert_eq!(entry.run_ids.len(), SUMMARY_LINKS);
                    assert_eq!(entry.artifact_ids.len(), SUMMARY_LINKS);
                }
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(ids.len(), 451);
        assert_eq!(reader.scans, 1, "unchanged pages must reuse the index");
        let stored: i64 = reader.snapshots[0]
            .db
            .query_row("SELECT count(*) FROM events", [], |row| row.get(0))
            .unwrap();
        assert_eq!(stored, 800, "unrelated records must never enter the index");
        assert_eq!(
            reader.snapshots[0].db.path(),
            Some(""),
            "index must be disposable"
        );
        let cache: i64 = reader.snapshots[0]
            .db
            .query_row("PRAGMA cache_size", [], |row| row.get(0))
            .unwrap();
        assert_eq!(cache, -2048);
        let mut cursor = None;
        let mut runs = BTreeSet::new();
        let mut artifacts = BTreeSet::new();
        let mut count = 0;
        loop {
            let page = reader.page(source.clone(), cursor.as_deref(), day);
            assert_eq!(page.status, HistoryStatus::Ready);
            for entry in page.entries {
                count += 1;
                runs.extend(entry.run_ids);
                artifacts.extend(entry.artifact_ids);
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(count, 350);
        assert_eq!(runs.len(), 350);
        assert_eq!(artifacts.len(), 350);
        assert_eq!(reader.scans, 1);
    }

    #[test]
    fn paginated_snapshot_survives_related_and_unrelated_appends() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        write_events(
            &path,
            (0..310).map(|i| event(&format!("entry{i}"), "question_asked", i)),
        );
        let source = source(&path, "w");
        let mut reader = Reader::default();
        let first = reader.page(source.clone(), None, None);
        let cursor = first.next_cursor.unwrap();
        let before = reader.page(source.clone(), Some(&cursor), None);
        for workstream in ["other", "w"] {
            let mut appended = event("new", "run_adopted", 999);
            appended.workstream_id = Some(workstream.into());
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            serde_json::to_writer(&mut file, &appended).unwrap();
            file.write_all(b"\n").unwrap();
            for _ in 0..6 {
                assert_eq!(reader.page(source.clone(), Some(&cursor), None), before);
            }
            let third = reader.page(source.clone(), before.next_cursor.as_deref(), None);
            assert_eq!(third.status, HistoryStatus::Ready);
            assert_eq!(third.entries[0].id, "entry109");
        }
        assert_eq!(
            reader.scans, 1,
            "pinned-page polls must not rebuild or evict their snapshot"
        );
        assert_eq!(reader.snapshots.len(), 1);
        assert_eq!(reader.page(source, None, None).entries[0].id, "new");
    }

    fn append_event(path: &Path, id: &str, workstream: &str) {
        use std::io::Write;
        let mut appended = event(id, "status_reported", 999);
        appended.workstream_id = Some(workstream.into());
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        serde_json::to_writer(&mut file, &appended).unwrap();
        file.write_all(b"\n").unwrap();
    }

    #[test]
    fn concurrent_growth_during_scan_index_and_prefix_keeps_complete_snapshot() {
        for phase in [Phase::Scan, Phase::Indexed, Phase::Prefix] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("ledger.jsonl");
            write_events(
                &path,
                (0..310).map(|i| event(&format!("entry{i}"), "question_asked", i)),
            );
            let source = source(&path, "w");
            let mut reader = Reader::default();
            let target = path.clone();
            let mut count = 0;
            reader.observer.hook = Some(Box::new(move |observed| {
                if observed == phase {
                    count += 1;
                    append_event(
                        &target,
                        &format!("concurrent{count}"),
                        if count % 2 == 0 { "w" } else { "other" },
                    );
                }
            }));
            let first = reader.page(source.clone(), None, None);
            assert_eq!(
                first.status,
                HistoryStatus::Ready,
                "initial index must survive concurrent growth"
            );
            let cursor = first.next_cursor.unwrap();
            let before = reader.page(source.clone(), Some(&cursor), None);
            append_event(&path, "trigger", "other");
            for _ in 0..6 {
                let page = reader.page(source.clone(), Some(&cursor), None);
                assert_eq!(
                    page.status,
                    HistoryStatus::Ready,
                    "prefix verification must not discard the snapshot on concurrent appends"
                );
                assert_eq!(page.entries, before.entries);
                assert_eq!(page.next_cursor, before.next_cursor);
                assert_eq!(page.entries[0].run_ids, BTreeSet::from(["run1".into()]));
                append_event(&path, "next-trigger", "other");
            }
            let third = reader.page(source.clone(), before.next_cursor.as_deref(), None);
            assert_eq!(third.entries[0].id, "entry109");
            assert_eq!(reader.scans, 1);
            assert_eq!(reader.snapshots.len(), 1);
            // A real prefix rewrite still invalidates, even while appends race.
            let text = std::fs::read_to_string(&path).unwrap();
            std::fs::write(&path, text.replace("entry0", "CHANGED")).unwrap();
            assert!(
                reader
                    .page(source.clone(), Some(&cursor), None)
                    .reset_required
            );
            reader.observer.hook = None;
            let fresh = reader.page(source, None, None);
            assert_eq!(fresh.status, HistoryStatus::Ready);
            assert_eq!(
                reader.scans, 2,
                "a failed candidate must not poison the next build"
            );
        }
    }

    #[test]
    fn metadata_collisions_never_prove_cached_prefix_content() {
        for cursor_page in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("ledger.jsonl");
            write_events(
                &path,
                (0..110).map(|i| event(&format!("entry{i}"), "question_asked", i)),
            );
            let source = source(&path, "w");
            let mut reader = Reader::default();
            let cursor = reader.page(source.clone(), None, None).next_cursor.unwrap();
            let original = std::fs::read_to_string(&path).unwrap();
            std::fs::write(&path, original.replace("entry109", "CHANGED9")).unwrap();
            // Force the exact observed Linux failure: changed bytes share all
            // cached metadata fields. This is deterministic on every filesystem.
            reader.snapshots[0].stamp = Stamp::of(&std::fs::metadata(&path).unwrap());
            let page = reader.page(source, cursor_page.then_some(cursor.as_str()), None);
            if cursor_page {
                assert!(page.reset_required);
            } else {
                assert_eq!(page.entries[0].id, "CHANGED9");
                assert_eq!(reader.scans, 2);
            }
        }
    }

    #[test]
    fn concurrent_prefix_changes_invalidate_without_poisoning_new_builds() {
        for phase in [Phase::Scan, Phase::Indexed, Phase::Prefix] {
            for mutation in ["replace", "truncate", "rewrite"] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("ledger.jsonl");
                write_events(
                    &path,
                    (0..110).map(|i| event(&format!("entry{i}"), "question_asked", i)),
                );
                let source = source(&path, "w");
                let mut reader = Reader::default();
                let cursor = if phase == Phase::Prefix {
                    let cursor = reader.page(source.clone(), None, None).next_cursor;
                    append_event(&path, "trigger", "other");
                    cursor
                } else {
                    None
                };
                let target = path.clone();
                let mut changed = false;
                reader.observer.hook = Some(Box::new(move |observed| {
                    if observed != phase || changed {
                        return;
                    }
                    changed = true;
                    match mutation {
                        "replace" => {
                            let text = std::fs::read(&target).unwrap();
                            std::fs::rename(&target, target.with_extension("retired")).unwrap();
                            std::fs::write(&target, text).unwrap();
                        }
                        "truncate" => std::fs::OpenOptions::new()
                            .write(true)
                            .open(&target)
                            .unwrap()
                            .set_len(16)
                            .unwrap(),
                        "rewrite" => {
                            let text = std::fs::read_to_string(&target).unwrap();
                            std::fs::write(&target, text.replace("PRIVATE_ACTOR", "PRIVATE_OTHER"))
                                .unwrap();
                        }
                        _ => unreachable!(),
                    }
                }));
                let invalid = reader.page(source.clone(), cursor.as_deref(), None);
                assert!(
                    invalid.reset_required,
                    "confirmed {mutation} must invalidate the snapshot"
                );
                assert!(invalid.entries.is_empty());
                assert!(
                    reader.snapshots.is_empty(),
                    "invalid prefixes must never enter or remain in cache"
                );
                reader.observer.hook = None;
                write_events(
                    &path,
                    (0..110).map(|i| event(&format!("fresh{i}"), "question_asked", i)),
                );
                let rebuilt = reader.page(source, None, None);
                assert_eq!(rebuilt.status, HistoryStatus::Ready);
                assert_eq!(rebuilt.entries[0].id, "fresh109");
            }
        }
    }

    #[test]
    fn final_concurrent_observation_never_memoizes_an_unproven_signature() {
        for grow in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("ledger.jsonl");
            write_events(
                &path,
                (0..110).map(|i| event(&format!("entry{i}"), "question_asked", i)),
            );
            let source = source(&path, "w");
            let mut reader = Reader::default();
            let cursor = reader.page(source.clone(), None, None).next_cursor.unwrap();
            append_event(&path, "trigger", "other");
            let target = path.clone();
            let mut passes = 0;
            reader.observer.hook = Some(Box::new(move |phase| {
                if phase != Phase::Prefix {
                    return;
                }
                passes += 1;
                if passes == 2 {
                    let text = std::fs::read_to_string(&target).unwrap();
                    std::fs::write(&target, text.replace("PRIVATE_ACTOR", "PRIVATE_OTHER"))
                        .unwrap();
                }
                if passes == 1 || grow {
                    append_event(&target, &format!("pass{passes}"), "other");
                }
            }));
            let inconclusive = reader.page(source.clone(), Some(&cursor), None);
            assert!(
                !inconclusive.reset_required,
                "an observation after the last read is retryable"
            );
            assert_eq!(reader.snapshots.len(), 1, "retry must preserve the cursor");
            reader.observer.hook = None;
            assert!(
                reader.page(source, Some(&cursor), None).reset_required,
                "the changed signature must be reverified, never reused as proven"
            );
            assert!(reader.snapshots.is_empty());
        }
    }

    #[test]
    fn retryable_prefix_observation_keeps_the_cursor_and_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        write_events(
            &path,
            (0..310).map(|i| event(&format!("entry{i}"), "question_asked", i)),
        );
        let source = source(&path, "w");
        let mut reader = Reader::default();
        let cursor = reader.page(source.clone(), None, None).next_cursor.unwrap();
        let expected = reader.page(source.clone(), Some(&cursor), None);
        append_event(&path, "trigger", "other");
        let target = path.clone();
        reader.observer.hook = Some(Box::new(move |phase| {
            if phase == Phase::Prefix {
                std::fs::rename(&target, target.with_extension("temporarily-missing")).unwrap();
            }
        }));
        let retry = reader.page(source.clone(), Some(&cursor), None);
        assert_eq!(retry.status, HistoryStatus::Unavailable);
        assert!(!retry.reset_required);
        assert_eq!(reader.snapshots.len(), 1);
        reader.observer.hook = None;
        std::fs::rename(path.with_extension("temporarily-missing"), &path).unwrap();
        assert_eq!(reader.page(source.clone(), Some(&cursor), None), expected);
        assert_eq!(
            reader
                .page(source, expected.next_cursor.as_deref(), None)
                .entries[0]
                .id,
            "entry109"
        );
        assert_eq!(reader.scans, 1);
    }

    #[test]
    fn snapshot_prefix_proof_handles_partial_tails_and_repair() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        write_events(
            &path,
            (0..110).map(|i| event(&format!("entry{i}"), "question_asked", i)),
        );
        let base = std::fs::read(&path).unwrap();
        let mut tail = event("completed", "question_asked", 999);
        tail.actor = "é".into();
        let serialized = serde_json::to_vec(&tail).unwrap();
        let cut = serialized
            .windows(2)
            .position(|bytes| bytes == [0xc3, 0xa9])
            .unwrap()
            + 1;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(&serialized[..cut]).unwrap();
        let source = source(&path, "w");
        let mut reader = Reader::default();
        let first = reader.page(source.clone(), None, None);
        assert_eq!(first.status, HistoryStatus::Incomplete);
        let cursor = first.next_cursor.unwrap();
        let before = reader.page(source.clone(), Some(&cursor), None);
        file.write_all(&serialized[cut..]).unwrap();
        file.write_all(b"\n").unwrap();
        assert_eq!(reader.page(source.clone(), Some(&cursor), None), before);
        assert_eq!(
            reader.page(source.clone(), None, None).status,
            HistoryStatus::Ready
        );
        std::fs::write(&path, [base.as_slice(), b"{bad-tail"].concat()).unwrap();
        let torn = reader.page(source.clone(), None, None).next_cursor.unwrap();
        crate::ledger::flush(&path, &[event("repair", "run_adopted", 1000)]).unwrap();
        assert!(
            reader.page(source, Some(&torn), None).reset_required,
            "repair rewrites the saved prefix even when the final file grows"
        );
    }

    #[test]
    fn cursors_are_scoped_and_reset_on_changes_or_bounded_cache_eviction() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        write_events(
            &path,
            (0..110).map(|i| event(&format!("entry{i}"), "question_asked", i)),
        );
        let source = source(&path, "w");
        let mut reader = Reader::default();
        let first = reader.page(source.clone(), None, None);
        let cursor = first.next_cursor.unwrap();
        assert!(
            reader
                .page(
                    Source {
                        workstream_id: "other".into(),
                        ..source.clone()
                    },
                    Some(&cursor),
                    None
                )
                .reset_required
        );
        assert!(
            reader
                .page(source.clone(), Some(&cursor), Some(0))
                .reset_required
        );
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        serde_json::to_writer(&mut file, &event("new", "run_adopted", 999)).unwrap();
        file.write_all(b"\n").unwrap();
        assert_eq!(
            reader.page(source.clone(), Some(&cursor), None).status,
            HistoryStatus::Ready
        );
        assert_eq!(reader.page(source.clone(), None, None).entries[0].id, "new");
        assert_eq!(reader.scans, 2);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("PRIVATE_ACTOR", "PRIVATE_OTHER")).unwrap();
        reader.page(source.clone(), None, None);
        assert_eq!(reader.scans, 3, "same-size rewrite must invalidate cache");
        let mut deleted = (*source.deleted).clone();
        deleted.insert("new".into());
        let filtered = reader.page(
            Source {
                deleted: Arc::new(deleted),
                ..source.clone()
            },
            None,
            None,
        );
        assert_ne!(filtered.entries[0].id, "new");
        let latest = reader.page(source.clone(), None, None).next_cursor.unwrap();
        for i in 0..SNAPSHOTS {
            reader.page(
                Source {
                    workstream_id: format!("ws{i}"),
                    ..source.clone()
                },
                None,
                None,
            );
        }
        assert_eq!(reader.snapshots.len(), SNAPSHOTS);
        assert!(
            reader.page(source, Some(&latest), None).reset_required,
            "evicted cursor must not silently change pages"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no persistent derived files beside ledger"
        );
    }
}
