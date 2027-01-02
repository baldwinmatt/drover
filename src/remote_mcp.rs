//! Execution-host MCP state. Capabilities authorize one run; a durable outbox
//! retains reports and questions until the hub acknowledges their stable IDs.
use crate::daemon::Request;
use crate::herdr::{HerdrClient, HerdrError};
use crate::state::TurnMark;
use crate::state::{
    InputOutcome, Question, QuestionStatus, Run, RunStatus, WithdrawTarget, MAX_TEXT,
};
use crate::work::WorkIntent;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteEvent {
    #[serde(default)]
    pub sequence: u64,
    pub id: String,
    pub run_id: String,
    pub emitted_ms: u64,
    pub payload: RemotePayload,
    #[serde(default)]
    pub instance: Option<RemoteInstance>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteInstance {
    pub pane_id: String,
    pub terminal_id: String,
    pub agent_session: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemotePayload {
    Status {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completion_outcome: Option<crate::state::CompletionOutcome>,
        #[serde(default)]
        completed: bool,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ticket_gate: Option<crate::state::TicketGate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parts: Option<Box<crate::state::StatusParts>>,
    },
    Tool {
        request: Value,
    },
    Question {
        question: Question,
    },
    QuestionBatch {
        view: crate::state::QuestionBatchView,
    },
    Delivered {
        question_id: String,
    },
    Wake {
        question_id: String,
        outcome: InputOutcome,
    },
    /// A `drover_work` call, answered by a [`RemoteWorkReply`]. Queued only for
    /// a hub that says it relays work (an older one cannot parse it), and
    /// withdrawn when the call ends, so nothing is recorded late.
    Work {
        request_id: String,
        repository: String,
        branch: Option<String>,
        pull_request: Option<u64>,
        intent: WorkIntent,
    },
    /// A `drover_send_message` call, relayed like [`Self::Work`].
    Message {
        request_id: String,
        to_run: String,
        message_id: String,
        text: String,
    },
    /// A `drover_wait` call, relayed like [`Self::Work`].
    Wait {
        request_id: String,
        target: crate::waits::WaitTarget,
        deadline_seconds: Option<u64>,
    },
    CancelWait {
        request_id: String,
        wait_id: String,
    },
    /// A `drover_withdraw_question` call, relayed like [`Self::Work`]: only the
    /// hub knows every saved answer.
    Withdraw {
        request_id: String,
        target: WithdrawTarget,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteAnswer {
    pub run_id: String,
    pub question_id: String,
    pub answer: String,
    #[serde(default)]
    pub batch_id: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub shared_note: Option<String>,
}
impl RemotePayload {
    /// The ID a relayed call waits on; `None` for what the hub only records.
    pub(crate) fn relay_id(&self) -> Option<&str> {
        match self {
            Self::Work { request_id, .. }
            | Self::Message { request_id, .. }
            | Self::Wait { request_id, .. }
            | Self::CancelWait { request_id, .. }
            | Self::Withdraw { request_id, .. } => Some(request_id),
            _ => None,
        }
    }
}

/// The relayed calls the syncing hub takes.
/// Each is additive (ADR 0002): an older hub sends none of them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubRelays {
    #[serde(default, rename = "relays_work")]
    pub work: bool,
    #[serde(default, rename = "relays_messages")]
    pub messages: bool,
    #[serde(default, rename = "relays_waits")]
    pub waits: bool,
    #[serde(default, rename = "relays_withdrawals")]
    pub withdrawals: bool,
}

/// The hub's answer to one relayed call: a `drover_work` report or a message
/// receipt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayReply {
    pub request_id: String,
    pub outcome: Result<Value, String>,
}
/// How long a relayed call waits for the hub's next syncs.
const RELAY_WAIT: Duration = Duration::from_secs(15);
const WORK_UNKNOWN: &str = "The hub has not answered, so who is working on this is unknown. That is not the same as nobody: do not push, rerun checks or merge on the strength of it; ask the owner if you cannot wait.";
const MESSAGE_UNSENT: &str = "The hub cannot take messages from this host yet; nothing was sent.";
const MESSAGE_UNKNOWN: &str = "The hub has not answered, so your message may or may not be queued. Send it again with the same request_id; it is never queued twice.";
const WAIT_UNSENT: &str = "The hub cannot take waits from this host yet; nothing was registered.";
const WAIT_UNKNOWN: &str = "The hub has not answered, so the wait may or may not be registered. Call again: an identical wait for a run is not registered twice.";
const CANCEL_UNKNOWN: &str =
    "The hub has not answered, so the wait may or may not be cancelled. Call again.";
const WITHDRAW_UNSENT: &str =
    "The hub cannot take withdrawals from this host yet; nothing was withdrawn.";
const WITHDRAW_UNKNOWN: &str = "The hub has not answered, so the question may or may not be withdrawn. Call again: withdrawing twice is safe, and a saved answer is returned.";
const WORK_UNRECORDED: &str =
    "Your claim or release may not be recorded; call again once the hub answers.";
/// A page stays comfortably below the spoke's one MiB frame limit, even
/// with JSON escaping and reply envelopes. No accepted event exceeds half a page.
pub const SYNC_BYTES: usize = 256 * 1024;
pub const SYNC_ITEMS: usize = 32;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteSync {
    pub events: Vec<RemoteEvent>,
    pub answer_receipts: Vec<String>,
    pub next: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Channel {
    run: Run,
    token: String,
}
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct Data {
    #[serde(default)]
    retired_runs: BTreeSet<String>,
    #[serde(default)]
    question_batches: Vec<crate::state::QuestionBatch>,
    #[serde(default)]
    herdr_targets_migrated: bool,
    #[serde(default)]
    channels: BTreeMap<String, Channel>,
    #[serde(default)]
    tool_reports: BTreeMap<String, Value>,
    #[serde(default)]
    next_sequence: u64,
    #[serde(default)]
    questions: Vec<Question>,
    #[serde(default)]
    outbox: Vec<RemoteEvent>,
}
struct Durable {
    path: PathBuf,
    data: Data,
    /// In memory only: set while the last save landed but its directory sync
    /// failed. Cleared by the next save whose sync is confirmed.
    durability_warning: Option<String>,
    /// Test seam: what the last save logged (`Some(true)` warned, `Some(false)`
    /// cleared); `None` when it stayed quiet.
    #[cfg(test)]
    last_log: Option<bool>,
}
impl Durable {
    fn open(path: PathBuf) -> Result<Self> {
        let mut data: Data = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).context("invalid execution-host MCP state")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Data::default(),
            Err(e) => return Err(e.into()),
        };
        // Older protocol states predate sequence cursors. Preserve order and IDs.
        for e in &mut data.outbox {
            if e.sequence == 0 {
                data.next_sequence += 1;
                e.sequence = data.next_sequence;
            }
            data.next_sequence = data.next_sequence.max(e.sequence);
        }
        let mut s = Self {
            path,
            data,
            durability_warning: None,
            #[cfg(test)]
            last_log: None,
        };
        if !s.data.herdr_targets_migrated {
            s.edit(|data| {
                for channel in data.channels.values_mut() {
                    let run = &mut channel.run;
                    if run.herdr_target.is_none()
                        && run.spoke_id.is_some()
                        && !run.herdr_session.trim().is_empty()
                    {
                        run.herdr_target = Some(crate::herdr::HerdrTarget::tui(&run.herdr_session));
                    }
                }
                data.herdr_targets_migrated = true;
                Ok(())
            })?;
        }
        // Their callers went with the last process.
        s.edit(drop_relayed_events)?;
        let interrupted: Vec<_> = s
            .data
            .questions
            .iter()
            .filter(|q| q.wake_outcome == Some(InputOutcome::Sending))
            .map(|q| (q.run_id.clone(), q.id.clone()))
            .collect();
        if !interrupted.is_empty() {
            s.edit(|d| {
                for (run_id, id) in interrupted {
                    d.questions
                        .iter_mut()
                        .find(|q| q.id == id)
                        .unwrap()
                        .wake_outcome = Some(InputOutcome::DeliveryUnknown);
                    event(
                        d,
                        &run_id,
                        RemotePayload::Wake {
                            question_id: id,
                            outcome: InputOutcome::DeliveryUnknown,
                        },
                    );
                }
                Ok(())
            })?;
        }
        Ok(s)
    }
    /// Writes the file. `Err` means nothing landed (open, write, fsync or
    /// rename failed); a returned `Replaced` may still carry a failed
    /// directory sync, in which case the new bytes are on disk.
    fn write(&self) -> Result<crate::durable::Replaced> {
        for event in &self.data.outbox {
            ensure!(
                serde_json::to_vec(event)?.len() <= SYNC_BYTES / 2,
                "remote event exceeds replay page limit"
            );
        }
        private_replace(&self.path, &self.data)
    }
    /// Logs only on the transition into the warned state, and once when it
    /// clears, so a persistent fault does not print on every save.
    fn record_sync(&mut self, replaced: crate::durable::Replaced) {
        let was_warned = self.durability_warning.is_some();
        self.durability_warning = replaced.sync_error().map(|error| {
            format!(
                "Durability not confirmed: execution-host state {} was written but its directory sync failed ({error:#}); recent changes may not survive a power loss",
                self.path.display()
            )
        });
        let now_warned = self.durability_warning.is_some();
        if was_warned != now_warned {
            match &self.durability_warning {
                Some(message) => eprintln!("{message}"),
                None => eprintln!(
                    "Durability confirmed again: execution-host state {} synced",
                    self.path.display()
                ),
            }
        }
        #[cfg(test)]
        {
            self.last_log = (was_warned != now_warned).then_some(now_warned);
        }
    }
    fn edit<T>(&mut self, f: impl FnOnce(&mut Data) -> Result<T>) -> Result<T> {
        let old = self.data.clone();
        let result = f(&mut self.data).and_then(|value| {
            ensure!(
                self.data
                    .channels
                    .keys()
                    .all(|id| !self.data.retired_runs.contains(id))
                    && self
                        .data
                        .questions
                        .iter()
                        .all(|q| !self.data.retired_runs.contains(&q.run_id))
                    && self
                        .data
                        .question_batches
                        .iter()
                        .all(|b| !self.data.retired_runs.contains(&b.run_id))
                    && self
                        .data
                        .outbox
                        .iter()
                        .all(|e| !self.data.retired_runs.contains(&e.run_id)),
                "Run capability retired; delayed records rejected"
            );
            Ok(value)
        });
        match result {
            Ok(v) if self.data == old => Ok(v),
            // The rename landing means disk holds the new state: keep it in
            // memory too and warn. Only a failure before the rename rolls back.
            Ok(v) => match self.write() {
                Ok(replaced) => {
                    self.record_sync(replaced);
                    Ok(v)
                }
                Err(e) => {
                    self.data = old;
                    Err(e)
                }
            },
            Err(e) => {
                self.data = old;
                Err(e)
            }
        }
    }
}
fn private_replace(path: &Path, value: &impl Serialize) -> Result<crate::durable::Replaced> {
    crate::durable::replace(
        path,
        &serde_json::to_vec_pretty(value)?,
        crate::durable::Temp::Fixed("json.tmp"),
    )
}
#[cfg(test)]
fn private_json(path: &Path, value: &impl Serialize) -> Result<()> {
    private_replace(path, value)?.require_synced()
}
const ANSWER_CONFLICTS_FILE: &str = "answer-conflicts.jsonl";
const MAX_ANSWER_CONFLICTS: usize = 100;
#[derive(Serialize, Deserialize)]
struct AnswerConflict {
    run_id: String,
    question_id: String,
    answered_ms: u64,
    conflict_ms: u64,
}
/// Appends one bounded record per conflicted question (no answer text). Best
/// effort: a write failure is logged and never blocks the sync batch.
fn record_answer_conflict(dir: &Path, record: AnswerConflict) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = dir.join(ANSWER_CONFLICTS_FILE);
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<&str> = existing.lines().filter(|l| !l.is_empty()).collect();
    if lines.iter().any(|l| {
        serde_json::from_str::<AnswerConflict>(l)
            .is_ok_and(|r| r.run_id == record.run_id && r.question_id == record.question_id)
    }) {
        return;
    }
    let result = (|| -> Result<()> {
        let line = serde_json::to_string(&record)?;
        if lines.len() >= MAX_ANSWER_CONFLICTS {
            lines.drain(..lines.len() + 1 - MAX_ANSWER_CONFLICTS);
            let mut body = lines.join("\n");
            body.push('\n');
            body.push_str(&line);
            body.push('\n');
            let tmp = path.with_extension("jsonl.tmp");
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            // mode() applies on creation only; tighten a leftover temp file.
            f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
            f.write_all(body.as_bytes())?;
            f.sync_all()?;
            std::fs::rename(tmp, &path)?;
            return crate::sync_parent(&path);
        }
        let mut f = crate::durable::private_create(&path, false)?;
        writeln!(f, "{line}")?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = result {
        eprintln!(
            "could not record answer conflict for {}: {e}",
            record.question_id
        );
    }
}
fn drop_relayed_events(d: &mut Data) -> Result<()> {
    d.outbox.retain(|e| e.payload.relay_id().is_none());
    Ok(())
}
fn event(d: &mut Data, run: &str, payload: RemotePayload) {
    d.next_sequence += 1;
    d.outbox.push(RemoteEvent {
        sequence: d.next_sequence,
        id: format!("event_{}", crate::random_hex(16)),
        run_id: run.into(),
        emitted_ms: crate::state::now_ms(),
        payload,
        instance: d.channels.get(run).and_then(|c| {
            Some(RemoteInstance {
                pane_id: c.run.pane_id.clone()?,
                terminal_id: c.run.terminal_id.clone()?,
                agent_session: c.run.agent_session.clone(),
            })
        }),
    });
}
fn text(s: &str, limit: usize) -> Result<String> {
    let s = s.trim();
    ensure!(
        !s.is_empty() && s.chars().count() <= limit,
        "text must contain 1 to {limit} characters"
    );
    Ok(s.into())
}
fn question(d: &Data, run: &str, id: &str) -> Result<Question> {
    d.questions
        .iter()
        .find(|q| q.id == id && q.run_id == run)
        .cloned()
        .context("unknown question for this run")
}

fn batch_view(d: &Data, run: &str, id: &str) -> Result<crate::state::QuestionBatchView> {
    let batch = d
        .question_batches
        .iter()
        .find(|b| b.id == id && b.run_id == run)
        .context("unknown batch for this run")?
        .clone();
    let questions = batch
        .question_ids
        .iter()
        .map(|id| question(d, run, id))
        .collect::<Result<Vec<_>>>()?;
    Ok(crate::state::QuestionBatchView { batch, questions })
}

/// How long the owner's input waits for the spoke's own typing to finish.
const PANE_INPUT_WAIT: Duration = Duration::from_secs(3);

type Typed = HashMap<String, std::time::Instant>;

pub struct RemoteMcp {
    store: Mutex<Durable>,
    dir: PathBuf,
    socket: PathBuf,
    exe: PathBuf,
    herdr: HerdrClient,
    answered: tokio::sync::Notify,
    waits: Mutex<BTreeMap<String, usize>>,
    /// Held while typing into a pane. It records when a prompt or wake was
    /// last typed into each one.
    input: tokio::sync::Mutex<Typed>,
    /// What the hub that last synced relays.
    hub_relays: Mutex<HubRelays>,
    /// Relayed calls still waiting, by request ID.
    relay_calls: Mutex<BTreeMap<String, oneshot::Sender<Result<Value, String>>>>,
}
/// One relayed call, withdrawn however it ends.
struct RelayCall<'a> {
    mcp: &'a RemoteMcp,
    id: String,
}
impl Drop for RelayCall<'_> {
    fn drop(&mut self) {
        self.mcp.relay_calls.lock().unwrap().remove(&self.id);
        let withdrawn = self.mcp.store.lock().unwrap().edit(|d| {
            d.outbox.retain(|e| e.payload.relay_id() != Some(&self.id));
            Ok(())
        });
        if let Err(error) = withdrawn {
            eprintln!("could not withdraw an unanswered relayed call: {error:#}");
        }
    }
}
struct Waiting<'a> {
    mcp: &'a RemoteMcp,
    id: String,
}
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut w = self.mcp.waits.lock().unwrap();
        if let Some(n) = w.get_mut(&self.id) {
            *n -= 1;
            if *n == 0 {
                w.remove(&self.id);
            }
        }
    }
}
impl RemoteMcp {
    pub fn open(dir: &Path, socket: &Path, herdr: HerdrClient) -> Result<Self> {
        let dir = std::fs::canonicalize(dir)?;
        Ok(Self {
            store: Mutex::new(Durable::open(dir.join("agent-state.json"))?),
            socket: std::fs::canonicalize(socket).unwrap_or(if socket.is_absolute() {
                socket.to_path_buf()
            } else {
                std::env::current_dir()?.join(socket)
            }),
            exe: std::env::current_exe()?,
            dir,
            herdr,
            answered: tokio::sync::Notify::new(),
            hub_relays: Mutex::default(),
            relay_calls: Mutex::default(),
            waits: Mutex::default(),
            input: Default::default(),
        })
    }
    /// The unconfirmed-durability warning, if the last state save landed but
    /// its directory sync failed. Not persisted.
    pub fn durability_warning(&self) -> Option<String> {
        self.store.lock().unwrap().durability_warning.clone()
    }
    pub(crate) fn prepare(&self, run: Run) -> Result<crate::mcp::LaunchSetup> {
        ensure!(
            run.id.starts_with("run_")
                && run
                    .id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "invalid run ID"
        );
        ensure!(
            crate::workflow::is_supported_cli(&run.cli)
                && run.herdr_session == self.herdr.session
                && run.herdr_target.as_ref() == Some(&self.herdr.target()),
            "unsupported remote CLI or execution session"
        );
        let token = self.store.lock().unwrap().edit(|d| {
            ensure!(
                !d.retired_runs.contains(&run.id),
                "Run capability retired; registration refused"
            );
            if let Some(c) = d.channels.get(&run.id) {
                ensure!(
                    c.run.cli == run.cli
                        && c.run.cwd == run.cwd
                        && c.run.workstream_id == run.workstream_id
                        && c.run.spoke_id == run.spoke_id
                        && c.run.herdr_target == run.herdr_target
                        && c.run.herdr_session == run.herdr_session
                        && c.run.host == run.host
                        && c.run.launch == run.launch
                        && c.run.source_request_id == run.source_request_id
                        && c.run.source_preview == run.source_preview,
                    "run registration changed"
                );
                return Ok(c.token.clone());
            }
            let token = crate::random_hex(32);
            d.channels.insert(
                run.id.clone(),
                Channel {
                    run: run.clone(),
                    token: token.clone(),
                },
            );
            Ok(token)
        })?;
        crate::mcp::launch_setup_for_run_scoped(
            &self.dir.join("mcp"),
            &self.exe,
            &self.socket,
            &run,
            Some(&token),
        )
    }
    /// Record the terminal before starting the CLI, so its first MCP report can
    /// bind a conversation without permitting another pane to take over.
    pub async fn bind_start(&self, run_id: &str, pane: &str) -> Result<()> {
        let snapshot = self
            .herdr
            .panes()
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        let live = snapshot
            .iter()
            .find(|p| p.pane_id == pane)
            .context("new run pane missing")?;
        let terminal = live
            .terminal_id
            .clone()
            .context("new run terminal missing")?;
        self.store.lock().unwrap().edit(|d| {
            let Some(c) = d.channels.get_mut(run_id) else {
                return Ok(());
            };
            ensure!(
                c.run.pane_id.as_deref().is_none_or(|p| p == pane)
                    && c.run.terminal_id.as_ref().is_none_or(|t| t == &terminal),
                "run terminal changed"
            );
            c.run.pane_id = Some(pane.into());
            c.run.terminal_id = Some(terminal);
            Ok(())
        })
    }
    async fn capture(&self, run_id: &str) {
        let run = self
            .store
            .lock()
            .unwrap()
            .data
            .channels
            .get(run_id)
            .map(|c| c.run.clone());
        let Some(run) = run else { return };
        let Ok(panes) = self.herdr.panes().await else {
            return;
        };
        let Ok(live) = crate::verify::matching_instance(&run, &panes, &self.herdr.session) else {
            return;
        };
        let session = live.agent_session.clone();
        let _ = self.store.lock().unwrap().edit(|d| {
            let c = d.channels.get_mut(run_id).context("run missing")?;
            if c.run.pin_session(session) {
                c.run.status = RunStatus::Running;
            }
            Ok(())
        });
    }
    /// Idempotent scoped revocation after the hub has durably deleted a run.
    /// Serializes with native wake/prompt work and never sends terminal input.
    pub async fn retire(&self, run_ids: &[String]) -> Result<()> {
        ensure!(
            run_ids.len() <= SYNC_ITEMS
                && run_ids.iter().all(|id| id.starts_with("run_")
                    && id.len() <= 80
                    && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')),
            "Invalid retirement batch"
        );
        let _guard = self.input.lock().await;
        self.store.lock().unwrap().edit(|d| {
            for id in run_ids {
                if let Some(channel) = d.channels.get(id) {
                    ensure!(
                        channel.run.herdr_target.as_ref() == Some(&self.herdr.target()),
                        "Retirement target changed"
                    );
                }
                d.retired_runs.insert(id.clone());
                d.channels.remove(id);
            }
            d.questions.retain(|q| !run_ids.contains(&q.run_id));
            d.question_batches.retain(|b| !run_ids.contains(&b.run_id));
            d.outbox.retain(|e| !run_ids.contains(&e.run_id));
            d.tool_reports.retain(|key, _| {
                serde_json::from_str::<(String, String, String)>(key)
                    .map_or(true, |(run, _, _)| !run_ids.contains(&run))
            });
            Ok(())
        })?;
        self.answered.notify_waiters();
        Ok(())
    }
    pub fn sync(
        &self,
        acks: &[String],
        answers: &[RemoteAnswer],
        after: u64,
    ) -> Result<RemoteSync> {
        ensure!(
            acks.len() <= SYNC_ITEMS && answers.len() <= SYNC_ITEMS,
            "sync batch exceeds item limit"
        );
        ensure!(
            serde_json::to_vec(&(acks, answers))?.len() <= SYNC_BYTES,
            "sync batch exceeds byte limit"
        );
        let events = self.store.lock().unwrap().edit(|d| {
            for answer in answers {
                let Some(q) = d.questions.iter_mut().find(|q| q.id == answer.question_id && q.run_id == answer.run_id) else {
                    eprintln!("unknown remote question {}; receipting rejected answer", answer.question_id);
                    continue;
                };
                if !d.channels.get(&answer.run_id).is_some_and(|channel| channel.run.herdr_target.as_ref() == Some(&self.herdr.target())) {
                    eprintln!("answer run target is unverified or changed for {}; receipting rejected answer", answer.question_id);
                    continue;
                }
                if let Some(existing) = &q.answer {
                    if existing != &answer.answer {
                        eprintln!("conflicting answer for already-answered remote question {}; keeping saved answer and receipting replay", q.id);
                        record_answer_conflict(
                            &self.dir,
                            AnswerConflict {
                                run_id: q.run_id.clone(),
                                question_id: q.id.clone(),
                                answered_ms: q.answered_ms.unwrap_or(0),
                                conflict_ms: crate::state::now_ms(),
                            },
                        );
                    }
                    continue;
                }
                let answer_row = answer;
                let Ok(answer) = text(&answer_row.answer, MAX_TEXT) else {
                    eprintln!("invalid answer text for {}; receipting rejected answer", q.id);
                    continue;
                };
                if q.batch_id != answer_row.batch_id {
                    eprintln!("answer belongs to another batch for {}; receipting rejected answer", q.id);
                    continue;
                }
                if [&answer_row.note, &answer_row.shared_note].into_iter()
                    .flatten().any(|note| text(note, MAX_TEXT).is_err()) {
                    eprintln!("invalid answer note for {}; receipting rejected answer", q.id);
                    continue;
                }
                q.note = answer_row.note.clone();
                q.shared_note = answer_row.shared_note.clone();
                q.answer = Some(answer);
                q.status = QuestionStatus::AnswerSaved;
                q.answered_ms = Some(crate::state::now_ms());
            }
            d.outbox.retain(|e| !acks.contains(&e.id));
            let mut result = RemoteSync {
                answer_receipts: answers.iter().map(|a| a.question_id.clone()).collect(),
                ..RemoteSync::default()
            };
            for event in d.outbox.iter().filter(|e| e.sequence > after) {
                result.events.push(event.clone());
                if result.events.len() > SYNC_ITEMS
                    || serde_json::to_vec(&result)?.len() > SYNC_BYTES
                {
                    result.events.pop();
                    result.next = result.events.last().map(|e| e.sequence);
                    ensure!(
                        result.next.is_some(),
                        "remote event exceeds replay frame limit"
                    );
                    break;
                }
            }
            Ok(result)
        })?;
        self.answered.notify_waiters();
        Ok(events)
    }
    /// What the syncing hub says about relayed calls: which kinds it takes,
    /// and its answers to earlier ones.
    pub fn hub_relay(&self, relays: HubRelays, replies: Vec<RelayReply>) -> Result<()> {
        let before = std::mem::replace(&mut *self.hub_relays.lock().unwrap(), relays);
        // Nothing is queued for a kind that is off, so only a fall needs a purge.
        if before.work && !relays.work
            || before.messages && !relays.messages
            || before.waits && !relays.waits
            || before.withdrawals && !relays.withdrawals
        {
            self.store.lock().unwrap().edit(drop_relayed_events)?;
        }
        let mut calls = self.relay_calls.lock().unwrap();
        for reply in replies {
            if let Some(call) = calls.remove(&reply.request_id) {
                // A closed channel is a caller that has already given up.
                let _ = call.send(reply.outcome);
            }
        }
        Ok(())
    }

    /// Queue one call for the hub and wait for its answer. `None` when none
    /// came in time; the request is then withdrawn.
    async fn relay(
        &self,
        run_id: &str,
        payload: impl FnOnce(String) -> RemotePayload,
    ) -> Result<Option<Result<Value, String>>> {
        self.capture(run_id).await;
        let call = RelayCall {
            mcp: self,
            id: format!("relay_{}", crate::random_hex(16)),
        };
        let (reply, answered) = oneshot::channel();
        self.relay_calls
            .lock()
            .unwrap()
            .insert(call.id.clone(), reply);
        self.store.lock().unwrap().edit(|d| {
            event(d, run_id, payload(call.id.clone()));
            Ok(())
        })?;
        let answer = tokio::time::timeout(RELAY_WAIT, answered).await;
        Ok(answer.ok().and_then(Result::ok))
    }

    async fn work(
        &self,
        run_id: &str,
        repository: String,
        branch: Option<String>,
        pull_request: Option<u64>,
        intent: WorkIntent,
    ) -> Result<Value> {
        crate::work::targets(&repository, branch.as_deref(), pull_request)?;
        let mut unknown = json!({"unknown":WORK_UNKNOWN});
        if intent != WorkIntent::Check {
            unknown["unrecorded"] = json!(WORK_UNRECORDED);
        }
        if !self.hub_relays.lock().unwrap().work {
            return Ok(json!({"ok":true,"work":unknown}));
        }
        let answer = self
            .relay(run_id, |request_id| RemotePayload::Work {
                request_id,
                repository,
                branch,
                pull_request,
                intent,
            })
            .await?;
        match answer {
            Some(Ok(report)) => Ok(json!({"ok":true,"work":report})),
            Some(Err(error)) => anyhow::bail!(error),
            None => Ok(json!({"ok":true,"work":unknown})),
        }
    }

    async fn message(
        &self,
        run_id: &str,
        to_run: String,
        message_id: String,
        text: String,
    ) -> Result<Value> {
        crate::state::request_identity(&message_id)?;
        crate::state::check_prompt_text(&text)?;
        if !self.hub_relays.lock().unwrap().messages {
            return Ok(json!({"ok":true,"message":{"unsent":MESSAGE_UNSENT}}));
        }
        let answer = self
            .relay(run_id, |request_id| RemotePayload::Message {
                request_id,
                to_run,
                message_id,
                text,
            })
            .await?;
        match answer {
            Some(Ok(receipt)) => Ok(json!({"ok":true,"message":receipt})),
            Some(Err(error)) => anyhow::bail!(error),
            None => Ok(json!({"ok":true,"message":{"unknown":MESSAGE_UNKNOWN}})),
        }
    }

    async fn relay_wait(
        &self,
        run_id: &str,
        unknown: &str,
        payload: impl FnOnce(String) -> RemotePayload,
    ) -> Result<Value> {
        if !self.hub_relays.lock().unwrap().waits {
            return Ok(json!({"ok":true,"wait":{"unsent":WAIT_UNSENT}}));
        }
        match self.relay(run_id, payload).await? {
            Some(Ok(receipt)) => Ok(json!({"ok":true,"wait":receipt})),
            Some(Err(error)) => anyhow::bail!(error),
            None => Ok(json!({"ok":true,"wait":{"unknown":unknown}})),
        }
    }

    async fn withdraw(&self, run_id: &str, target: WithdrawTarget) -> Result<Value> {
        ensure!(self.hub_relays.lock().unwrap().withdrawals, WITHDRAW_UNSENT);
        let answer = self
            .relay(run_id, |request_id| RemotePayload::Withdraw {
                request_id,
                target,
            })
            .await?;
        let reply = answer
            .context(WITHDRAW_UNKNOWN)?
            .map_err(anyhow::Error::msg)?;
        let hub: Vec<Question> = serde_json::from_value(reply["questions"].clone())?;
        let questions = self.store.lock().unwrap().edit(|d| {
            hub.iter()
                .map(|settled| {
                    let q = d
                        .questions
                        .iter_mut()
                        .find(|q| q.id == settled.id && q.run_id == run_id)
                        .context("the hub settled another question")?;
                    if q.answer.is_none() {
                        if settled.answer.is_some() {
                            q.answer = settled.answer.clone();
                            q.note = settled.note.clone();
                            q.shared_note = settled.shared_note.clone();
                            q.answered_ms = settled.answered_ms;
                            q.status = QuestionStatus::AnswerSaved;
                        } else {
                            q.status = settled.status;
                        }
                    }
                    Ok(q.clone())
                })
                .collect::<Result<Vec<_>>>()
        })?;
        self.answered.notify_waiters();
        Ok(json!({"ok":true,"questions":questions}))
    }

    pub async fn agent(&self, token: &str, mut request: Request) -> Result<Value> {
        let operation = serde_json::to_value(&request)?;
        let name = operation
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or_default();
        ensure!(
            [
                "report_status",
                "ask_question",
                "ask_question_batch",
                "get_question_batch",
                "wait_answer",
                "ack_delivery",
                "report_artifact",
                "report_push",
                "work",
                "send_message",
                "wait",
                "cancel_wait",
                "withdraw"
            ]
            .contains(&name),
            "this capability does not authorize owner operations"
        );
        let run_id = operation
            .get("run_id")
            .and_then(Value::as_str)
            .context("run-scoped operation has no run ID")?
            .to_string();
        let allowed = self
            .store
            .lock()
            .unwrap()
            .data
            .channels
            .get(&run_id)
            .is_some_and(|c| c.token == token);
        ensure!(allowed, "invalid run capability");
        let original_operation = operation.clone();
        if ["report_artifact", "report_push"].contains(&name) {
            let report_id = operation["report_id"]
                .as_str()
                .context("missing report ID")?;
            let report_id = if name == "report_artifact" {
                report_id.trim()
            } else {
                report_id
            };
            let key = serde_json::to_string(&(run_id.as_str(), name, report_id))?;
            if let Some(previous) = self.store.lock().unwrap().data.tool_reports.get(&key) {
                ensure!(
                    previous == &original_operation,
                    "report ID already belongs to another payload"
                );
                return Ok(json!({"ok":true,"queued":true}));
            }
        }
        if let Request::ReportArtifact {
            reference,
            group,
            type_detection,
            ..
        } = &mut request
        {
            use crate::artifacts::{ArtifactIdentity, ArtifactReference};
            *type_detection = None;
            match reference {
                ArtifactReference::File { host, path } => {
                    let run_host = self
                        .store
                        .lock()
                        .unwrap()
                        .data
                        .channels
                        .get(&run_id)
                        .context("Run capability retired")?
                        .run
                        .host
                        .clone();
                    ensure!(
                        host == "local" || host == &run_host,
                        "artifact file belongs to another execution host"
                    );
                    let original = path.clone();
                    let probe_host = run_host.clone();
                    let probe_path = original.clone();
                    let probe_group = *group;
                    let (detection, identity, access) = crate::filesystem_probe(move || {
                        let detection = crate::artifacts::detect_file(&probe_host, &probe_path);
                        let (identity, _, access) = crate::artifacts::identify(
                            ArtifactReference::File {
                                host: "local".into(),
                                path: probe_path,
                            },
                            probe_group,
                        )?;
                        Ok((detection, identity, access))
                    })
                    .await?;
                    *type_detection = Some(detection);
                    let resolved_path = match identity {
                        ArtifactIdentity::File { path, .. } => Some(path),
                        ArtifactIdentity::UnresolvedFile { .. } => None,
                        _ => unreachable!(),
                    };
                    *reference = ArtifactReference::ExecutionFile {
                        host: run_host,
                        path: original,
                        resolved_path,
                        access,
                    };
                }
                ArtifactReference::ExecutionFile { .. } => {
                    anyhow::bail!("execution-host observations cannot be supplied by the agent")
                }
                ArtifactReference::Url { .. } => {}
            }
        }
        match &mut request {
            Request::ReportArtifact {
                report_id,
                reference,
                group,
                title,
                handoff,
                ..
            } => {
                let (canonical_id, _, _, _) = crate::artifacts::validate_report(
                    report_id, reference, *group, title, *handoff,
                )?;
                *report_id = canonical_id;
            }
            Request::ReportPush {
                report_id,
                repository,
                reference,
                sha,
                ..
            } => {
                crate::provenance::validate_report(
                    report_id,
                    repository,
                    reference,
                    sha.as_deref(),
                )?;
            }
            _ => {}
        }
        let operation = serde_json::to_value(&request)?;
        match request {
            Request::ReportStatus {
                message,
                completed,
                completion_outcome,
                ticket_gate,
                parts,
                ..
            } => {
                self.capture(&run_id).await;
                let message = text(&message, MAX_TEXT)?;
                if let Some(gate) = &ticket_gate {
                    gate.validate()?;
                }
                let parts = crate::state::StatusParts::cleaned(parts)?;
                self.store.lock().unwrap().edit(|d| {
                    event(
                        d,
                        &run_id,
                        RemotePayload::Status {
                            message,
                            completed,
                            completion_outcome,
                            ticket_gate,
                            parts,
                        },
                    );
                    Ok(())
                })?;
                Ok(json!({"ok":true,"queued":true}))
            }
            Request::AskQuestion {
                text: raw, choices, ..
            } => {
                self.capture(&run_id).await;
                let question_text = text(&raw, crate::state::MAX_TEXT)?;
                ensure!(
                    choices.len() <= crate::state::MAX_CHOICES,
                    "too many choices"
                );
                let choices = choices
                    .iter()
                    .map(|s| text(s, crate::state::MAX_CHOICE_CHARS))
                    .collect::<Result<Vec<_>>>()?;
                let q = Question {
                    batch_id: None,
                    recommendation: None,
                    note: None,
                    shared_note: None,
                    id: format!("q_{}", crate::random_hex(16)),
                    run_id: run_id.clone(),
                    text: question_text,
                    choices,
                    status: QuestionStatus::Waiting,
                    answer: None,
                    asked_ms: crate::state::now_ms(),
                    answered_ms: None,
                    wake_outcome: None,
                    wake_wait: None,
                };
                self.store.lock().unwrap().edit(|d| {
                    d.questions.push(q.clone());
                    event(
                        d,
                        &run_id,
                        RemotePayload::Question {
                            question: q.clone(),
                        },
                    );
                    Ok(())
                })?;
                Ok(json!({"ok":true,"question":q}))
            }
            Request::AskQuestionBatch {
                request_id,
                questions,
                ..
            } => {
                self.capture(&run_id).await;
                let view = self.store.lock().unwrap().edit(|d| {
                    crate::state::request_identity(&request_id)?;
                    if let Some(batch) = d
                        .question_batches
                        .iter()
                        .find(|b| b.run_id == run_id && b.request_id == request_id)
                    {
                        ensure!(
                            batch.input == questions,
                            "batch request ID already belongs to another payload"
                        );
                        return batch_view(d, &run_id, &batch.id);
                    }
                    let view = crate::state::new_question_batch(&run_id, &request_id, questions)?;
                    // A batch is one existing outbox event, committed with all questions.
                    ensure!(
                        serde_json::to_vec(&view)?.len() < SYNC_BYTES / 2,
                        "question batch too large"
                    );
                    d.questions.extend(view.questions.clone());
                    d.question_batches.push(view.batch.clone());
                    event(
                        d,
                        &run_id,
                        RemotePayload::QuestionBatch { view: view.clone() },
                    );
                    Ok(view)
                })?;
                Ok(json!({"ok":true,"queued":true,"view":view}))
            }
            Request::Withdraw { target, .. } => self.withdraw(&run_id, target).await,
            Request::GetQuestionBatch { batch_id, .. } => {
                let view = batch_view(&self.store.lock().unwrap().data, &run_id, &batch_id)?;
                Ok(json!({"ok":true,"view":view}))
            }
            Request::WaitAnswer {
                question_id,
                wait_ms,
                ..
            } => {
                *self
                    .waits
                    .lock()
                    .unwrap()
                    .entry(question_id.clone())
                    .or_default() += 1;
                let _guard = Waiting {
                    mcp: self,
                    id: question_id.clone(),
                };
                let end =
                    tokio::time::Instant::now() + Duration::from_millis(wait_ms.min(3_600_000));
                loop {
                    let notified = self.answered.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    let q = question(&self.store.lock().unwrap().data, &run_id, &question_id)?;
                    if q.status != QuestionStatus::Waiting || tokio::time::Instant::now() >= end {
                        return Ok(json!({"ok":true,"question":q}));
                    }
                    tokio::select! {_=notified=>{},_=tokio::time::sleep_until(end)=>{}}
                }
            }
            Request::Work {
                repository,
                branch,
                pull_request,
                intent,
                ..
            } => {
                self.work(&run_id, repository, branch, pull_request, intent)
                    .await
            }
            Request::SendMessage {
                to_run,
                request_id,
                text,
                ..
            } => self.message(&run_id, to_run, request_id, text).await,
            Request::Wait {
                target,
                deadline_seconds,
                ..
            } => {
                self.relay_wait(&run_id, WAIT_UNKNOWN, |request_id| RemotePayload::Wait {
                    request_id,
                    target,
                    deadline_seconds,
                })
                .await
            }
            Request::CancelWait { wait_id, .. } => {
                self.relay_wait(&run_id, CANCEL_UNKNOWN, |request_id| {
                    RemotePayload::CancelWait {
                        request_id,
                        wait_id,
                    }
                })
                .await
            }
            Request::AckDelivery { question_id, .. } => {
                let q = self.store.lock().unwrap().edit(|d| {
                    let q = question(d, &run_id, &question_id)?;
                    ensure!(q.answer.is_some(), "question has no saved answer");
                    if q.status != QuestionStatus::Delivered {
                        let q = d
                            .questions
                            .iter_mut()
                            .find(|q| q.id == question_id)
                            .unwrap();
                        q.status = QuestionStatus::Delivered;
                        event(
                            d,
                            &run_id,
                            RemotePayload::Delivered {
                                question_id: question_id.clone(),
                            },
                        );
                    }
                    question(d, &run_id, &question_id)
                })?;
                Ok(json!({"ok":true,"question":q}))
            }
            _ => {
                ensure!(
                    ["report_artifact", "report_push"].contains(&name),
                    "unsupported run operation"
                );
                ensure!(
                    serde_json::to_vec(&operation)?.len() <= 65536,
                    "report too large"
                );
                let report_id = operation["report_id"]
                    .as_str()
                    .context("missing report ID")?;
                let key = serde_json::to_string(&(run_id.as_str(), name, report_id))?;
                if let Some(previous) = self.store.lock().unwrap().data.tool_reports.get(&key) {
                    ensure!(
                        previous == &original_operation,
                        "report ID already belongs to another payload"
                    );
                    return Ok(json!({"ok":true,"queued":true}));
                }
                self.capture(&run_id).await;
                self.store.lock().unwrap().edit(|d| {
                    let report_id = operation["report_id"]
                        .as_str()
                        .context("missing report ID")?;
                    let key = serde_json::to_string(&(run_id.as_str(), name, report_id))?;
                    if let Some(previous) = d.tool_reports.get(&key) {
                        ensure!(
                            previous == &original_operation,
                            "report ID already belongs to another payload"
                        );
                        return Ok(());
                    }
                    d.tool_reports.insert(key, original_operation);
                    event(d, &run_id, RemotePayload::Tool { request: operation });
                    Ok(())
                })?;
                Ok(json!({"ok":true,"queued":true}))
            }
        }
    }
    /// Type one prompt into the run's own pane, only while it is a verified
    /// idle instance. Every refusal before the send carries a kind that proves
    /// nothing was typed, so the hub can settle it as failed rather than unknown.
    pub async fn prompt_run(
        &self,
        run_id: &str,
        pane: &str,
        prompt: &str,
    ) -> Result<Option<TurnMark>, HerdrError> {
        let refuse = |kind: &str, message: &str| HerdrError {
            kind: kind.into(),
            message: message.into(),
        };
        let mut typed = self.input.lock().await;
        let run = self
            .store
            .lock()
            .unwrap()
            .data
            .channels
            .get(run_id)
            .map(|c| c.run.clone())
            .ok_or_else(|| refuse("unknown_run", "unknown remote run"))?;
        if run.pane_id.as_deref() != Some(pane) {
            return Err(refuse("identity_mismatch", "prompt targets another pane"));
        }
        let panes = self
            .herdr
            .panes()
            .await
            .map_err(|e| refuse("snapshot_failed", &e.message))?;
        let live = crate::verify::matching_instance(&run, &panes, &self.herdr.session)
            .map_err(|e| refuse("identity_mismatch", &e.reason))?;
        if !matches!(live.agent_status.as_deref(), Some("idle" | "done")) {
            return Err(refuse("not_idle", "run is not verified idle"));
        }
        let turn_mark = TurnMark::of(live);
        // Herdr's own message can echo its argv, which holds the prompt, and the
        // spoke journals this error. Keep the kind and drop the text.
        self.prompt_and_note(&mut typed, pane, prompt)
            .await
            .map_err(|e| HerdrError {
                message: match e.kind.as_str() {
                    "not_installed" => "Herdr is not installed on the host",
                    "timeout" => "Herdr did not answer in time; the prompt may have been typed",
                    "signal" => "Herdr was killed; the prompt may have been typed",
                    _ => "Herdr did not confirm the prompt; it may have been typed",
                }
                .into(),
                kind: e.kind,
            })?;
        Ok(turn_mark)
    }

    /// Every prompt the spoke types goes through here, so that
    /// [`Self::pane_input`] knows of it.
    async fn prompt_and_note(
        &self,
        typed: &mut Typed,
        pane: &str,
        prompt: &str,
    ) -> Result<(), HerdrError> {
        let sent = self.herdr.prompt(pane, prompt).await;
        typed.insert(pane.into(), std::time::Instant::now());
        sent
    }

    /// The owner's own typing from the pane view. It never lands behind a
    /// prompt or wake that was being typed into the same pane when it arrived.
    pub async fn pane_input(
        &self,
        pane: &str,
        cli: &str,
        identity: &str,
        text: &str,
        keys: &[String],
    ) -> Result<(), HerdrError> {
        let refuse = |message: &str| HerdrError::new("refused", message);
        let arrived = std::time::Instant::now();
        // The hub stops waiting for this reply, and keys typed after that would
        // land twice when the owner types them again.
        let Ok(typed) = tokio::time::timeout(PANE_INPUT_WAIT, self.input.lock()).await else {
            return Err(refuse(
                "refused: Drover is busy typing on this host; nothing was sent",
            ));
        };
        if typed.get(pane).is_some_and(|at| *at > arrived) {
            return Err(refuse(
                "refused: Drover was typing into the pane; try again",
            ));
        }
        self.herdr.type_into(pane, cli, identity, text, keys).await
    }

    async fn wake(&self) {
        let mut typed = self.input.lock().await;
        let pending: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .data
            .questions
            .iter()
            .filter(|q| {
                q.status == QuestionStatus::AnswerSaved
                    && q.wake_outcome.is_none()
                    && q.answered_ms
                        .is_some_and(|at| crate::state::now_ms().saturating_sub(at) > 1000)
            })
            .cloned()
            .collect();
        let mut woken = HashSet::new();
        for q in pending {
            if woken.contains(&q.run_id) {
                continue;
            }
            if self.waits.lock().unwrap().contains_key(&q.id) {
                continue;
            }
            let run = self
                .store
                .lock()
                .unwrap()
                .data
                .channels
                .get(&q.run_id)
                .map(|c| c.run.clone());
            let Some(run) = run else { continue };
            if run.agent_session.is_none() {
                continue;
            }
            let Ok(panes) = self.herdr.panes().await else {
                continue;
            };
            let Ok(live) = crate::verify::matching_instance(&run, &panes, &self.herdr.session)
            else {
                continue;
            };
            if !matches!(live.agent_status.as_deref(), Some("idle" | "done")) {
                continue;
            }
            if crate::herdr::input_would_stall(&run.cli, self.herdr.read_agent(&live.pane_id)).await
            {
                // One look per run and pass, however many answers it holds.
                woken.insert(q.run_id.clone());
                continue;
            }
            let screen = self.herdr.read_screen(&live.pane_id);
            if crate::herdr::input_box_hold(&run.cli, screen)
                .await
                .is_some()
            {
                woken.insert(q.run_id.clone());
                continue;
            }
            // The claim is the at-most-once guard for typing into the pane. Only
            // type when the claim is confirmed durable: a landed-but-unsynced
            // rename may be lost in a crash, and the same answer would then be
            // woken again. Leave it Sending; `Durable::open` turns a persisted
            // Sending into DeliveryUnknown, so it is never retried.
            let claim = {
                let mut store = self.store.lock().unwrap();
                let claimed = store.edit(|d| {
                    let q = d
                        .questions
                        .iter_mut()
                        .find(|x| x.id == q.id)
                        .context("question missing")?;
                    ensure!(
                        q.status == QuestionStatus::AnswerSaved && q.wake_outcome.is_none(),
                        "answer delivered or wake already attempted"
                    );
                    q.wake_outcome = Some(InputOutcome::Sending);
                    Ok(())
                });
                // Every save sets or clears the warning, so this is the claim's own.
                claimed.map(|()| store.durability_warning.is_none())
            };
            let Ok(confirmed) = claim else { continue };
            woken.insert(q.run_id.clone());
            if !confirmed {
                continue;
            }
            let prompt=format!("Drover saved the owner's answer to question {}. Call drover_get_answer with question_id \"{}\" to retrieve it; do not ask a new question.",q.id,q.id);
            let outcome = if self
                .prompt_and_note(&mut typed, &live.pane_id, &prompt)
                .await
                .is_ok()
            {
                InputOutcome::Submitted
            } else {
                InputOutcome::DeliveryUnknown
            };
            let _ = self.store.lock().unwrap().edit(|d| {
                d.questions
                    .iter_mut()
                    .find(|x| x.id == q.id)
                    .context("question missing")?
                    .wake_outcome = Some(outcome);
                event(
                    d,
                    &q.run_id,
                    RemotePayload::Wake {
                        question_id: q.id.clone(),
                        outcome,
                    },
                );
                Ok(())
            });
        }
    }
    pub fn start(self: &Arc<Self>) {
        let mcp = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                mcp.wake().await;
            }
        });
    }
}
impl From<anyhow::Error> for HerdrError {
    fn from(e: anyhow::Error) -> Self {
        Self {
            kind: "remote_mcp".into(),
            message: e.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn runs(dir: &Path) -> (Run, Run) {
        let mut s = crate::state::Store::open(dir.join("hub.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        (
            s.create_run(&w.id, "claude", "/tmp", "demo").unwrap(),
            s.create_run(&w.id, "claude", "/tmp", "demo").unwrap(),
        )
    }
    #[tokio::test]
    async fn padded_push_report_ids_are_independent_in_either_order_and_retry_exactly() {
        for ids in [["ship", " ship "], [" ship ", "ship"]] {
            let dir = tempfile::tempdir().unwrap();
            let (run, _) = runs(dir.path());
            let mcp = RemoteMcp::open(
                dir.path(),
                &dir.path().join("s.sock"),
                HerdrClient::new("missing", "demo"),
            )
            .unwrap();
            mcp.prepare(run.clone()).unwrap();
            let token = mcp.store.lock().unwrap().data.channels[&run.id]
                .token
                .clone();
            for (i, id) in ids.iter().enumerate() {
                let request = || Request::ReportPush {
                    run_id: run.id.clone(),
                    report_id: (*id).into(),
                    repository: "example/repo".into(),
                    reference: format!("refs/heads/branch-{i}"),
                    sha: None,
                };
                assert_eq!(mcp.agent(&token, request()).await.unwrap()["queued"], true);
                assert_eq!(mcp.agent(&token, request()).await.unwrap()["queued"], true);
            }
            assert_eq!(mcp.sync(&[], &[], 0).unwrap().events.len(), 2);
        }
    }

    /// Show Claude Code's input box holding `input` in `wake_fixture`'s pane.
    fn box_holding(dir: &Path, input: &str) {
        let rule = "─".repeat(20);
        std::fs::write(
            dir.join("screen"),
            format!("{rule}\n❯\u{a0}{input}\n{rule}\n"),
        )
        .unwrap();
    }

    async fn wake_fixture(dir: &Path, gate: bool) -> (Arc<RemoteMcp>, Run, String, Vec<String>) {
        use std::os::unix::fs::PermissionsExt;
        let (mut run, _) = runs(dir);
        run.pane_id = Some("pane".into());
        run.terminal_id = Some("terminal".into());
        run.agent_session = Some("conversation".into());
        run.status = RunStatus::Running;
        let script = dir.join("herdr");
        let snapshot = json!({"panes":[{"pane_id":"pane","terminal_id":"terminal","agent_status":"idle"}],"agents":[{"pane_id":"pane","agent":"claude","name":"run_fixture","agent_session":{"kind":"id","value":"conversation"}}]});
        std::fs::write(&script,format!("#!/bin/sh\ncase \"$3 $4\" in\n'api snapshot') {}printf '%s\\n' '{}' ;;\n'agent prompt') echo prompt >> '{}'; echo '{{}}' ;;\n'pane read') cat '{}' 2>/dev/null || true ;;\nesac\n", if gate { format!("if [ -e '{}' ]; then touch '{}'; while [ ! -e '{}' ]; do sleep 0.01; done; fi; ", dir.join("hold").display(), dir.join("entered").display(),dir.join("release").display()) } else {String::new()}, snapshot, dir.join("prompts").display(), dir.join("screen").display())).unwrap();
        box_holding(dir, "");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mcp = Arc::new(
            RemoteMcp::open(
                dir,
                &dir.join("s.sock"),
                HerdrClient::new(script.to_str().unwrap(), "demo"),
            )
            .unwrap(),
        );
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let mut ids = vec![];
        for text in ["First?", "Second?"] {
            let q = mcp
                .agent(
                    &token,
                    Request::AskQuestion {
                        run_id: run.id.clone(),
                        text: text.into(),
                        choices: vec![],
                    },
                )
                .await
                .unwrap();
            ids.push(q["question"]["id"].as_str().unwrap().to_owned());
        }
        mcp.sync(
            &[],
            &ids.iter()
                .map(|id| RemoteAnswer {
                    run_id: run.id.clone(),
                    question_id: id.clone(),
                    answer: "yes".into(),
                    batch_id: None,
                    note: None,
                    shared_note: None,
                })
                .collect::<Vec<_>>(),
            0,
        )
        .unwrap();
        mcp.store
            .lock()
            .unwrap()
            .edit(|d| {
                for q in &mut d.questions {
                    q.answered_ms = Some(0);
                }
                Ok(())
            })
            .unwrap();
        if gate {
            std::fs::write(dir.join("hold"), "hold").unwrap();
        }
        (mcp, run, token, ids)
    }

    #[tokio::test]
    async fn multiple_saved_answers_wake_a_run_only_once_per_pass() {
        let dir = tempfile::tempdir().unwrap();
        let (mcp, _, _, _) = wake_fixture(dir.path(), false).await;
        mcp.wake().await;
        assert_eq!(
            std::fs::read_to_string(dir.path().join("prompts"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }

    fn typed_prompts(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("prompts")).map_or(0, |s| s.lines().count())
    }

    fn wake_outcomes(mcp: &RemoteMcp) -> Vec<Option<InputOutcome>> {
        mcp.store
            .lock()
            .unwrap()
            .data
            .questions
            .iter()
            .map(|q| q.wake_outcome)
            .collect()
    }

    fn wake_reopen(dir: &Path) -> RemoteMcp {
        RemoteMcp::open(
            dir,
            &dir.join("s.sock"),
            HerdrClient::new(dir.join("herdr").to_str().unwrap(), "demo"),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_wake_waits_while_claude_s_input_box_holds_a_draft() {
        let dir = tempfile::tempdir().unwrap();
        let (mcp, _, _, _) = wake_fixture(dir.path(), false).await;
        box_holding(dir.path(), "draft words");
        mcp.wake().await;
        assert_eq!(typed_prompts(dir.path()), 0);
        assert_eq!(wake_outcomes(&mcp), [None, None]);

        box_holding(dir.path(), "");
        mcp.wake().await;
        assert_eq!(typed_prompts(dir.path()), 1);
    }

    #[tokio::test]
    async fn a_wake_claim_that_landed_unsynced_types_nothing_and_is_never_retried() {
        let dir = tempfile::tempdir().unwrap();
        let (mcp, _, _, _) = wake_fixture(dir.path(), false).await;
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            mcp.wake().await;
        }
        assert_eq!(
            typed_prompts(dir.path()),
            0,
            "unconfirmed claim must not type"
        );
        assert_eq!(wake_outcomes(&mcp)[0], Some(InputOutcome::Sending));
        assert_eq!(wake_outcomes(&mcp)[1], None, "one claim per run per pass");
        // Restart: the persisted Sending becomes DeliveryUnknown, never retried.
        drop(mcp);
        let mcp2 = wake_reopen(dir.path());
        assert_eq!(wake_outcomes(&mcp2)[0], Some(InputOutcome::DeliveryUnknown));
        mcp2.wake().await;
        assert_eq!(
            typed_prompts(dir.path()),
            1,
            "only the never-claimed second question"
        );
        assert_eq!(
            wake_outcomes(&mcp2)[0],
            Some(InputOutcome::DeliveryUnknown),
            "the interrupted claim is not woken again"
        );
    }

    #[tokio::test]
    async fn a_clean_wake_claim_types_once_and_a_reopen_does_not_wake_again() {
        let dir = tempfile::tempdir().unwrap();
        let (mcp, _, _, _) = wake_fixture(dir.path(), false).await;
        mcp.wake().await;
        assert_eq!(typed_prompts(dir.path()), 1);
        assert_eq!(wake_outcomes(&mcp)[0], Some(InputOutcome::Submitted));
        drop(mcp);
        let mcp2 = wake_reopen(dir.path());
        assert_eq!(wake_outcomes(&mcp2)[0], Some(InputOutcome::Submitted));
        mcp2.wake().await;
        // Only the second, never-woken question may type; the first stays Submitted.
        assert_eq!(typed_prompts(dir.path()), 2);
        assert_eq!(wake_outcomes(&mcp2)[0], Some(InputOutcome::Submitted));
        mcp2.wake().await;
        assert_eq!(typed_prompts(dir.path()), 2, "nothing is woken twice");
    }

    #[tokio::test]
    async fn acks_and_answers_saved_landed_unsynced_neither_redeliver_nor_reuse_sequences() {
        let dir = tempfile::tempdir().unwrap();
        let (mcp, run, token) = landed_fixture(dir.path());
        let asked = mcp.agent(&token, ask(&run, "Which?")).await.unwrap();
        let id = asked["question"]["id"].as_str().unwrap().to_string();
        let first = mcp.sync(&[], &[], 0).unwrap();
        assert!(!first.events.is_empty());
        let acked: Vec<String> = first.events.iter().map(|e| e.id.clone()).collect();
        let high = first.events.iter().map(|e| e.sequence).max().unwrap();
        let answer = RemoteAnswer {
            run_id: run.id.clone(),
            question_id: id.clone(),
            answer: "yes".into(),
            batch_id: None,
            note: None,
            shared_note: None,
        };
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            mcp.sync(&acked, std::slice::from_ref(&answer), 0).unwrap();
        }
        assert!(mcp.durability_warning().is_some());
        let again = mcp.sync(&[], &[], 0).unwrap();
        assert!(
            again.events.iter().all(|e| !acked.contains(&e.id)),
            "acked events are not delivered again"
        );
        let reopened = Durable::open(dir.path().join("agent-state.json")).unwrap();
        assert!(reopened.data.outbox.iter().all(|e| !acked.contains(&e.id)));
        assert_eq!(reopened.data.questions[0].answer.as_deref(), Some("yes"));
        // New events continue after the old high-water mark, in memory and on disk.
        mcp.agent(&token, ask(&run, "Next?")).await.unwrap();
        let next = mcp.sync(&[], &[], 0).unwrap();
        assert!(!next.events.is_empty());
        assert!(next.events.iter().all(|e| e.sequence > high));
        let disk = Durable::open(dir.path().join("agent-state.json")).unwrap();
        assert!(disk.data.next_sequence > high);
        assert!(disk.data.outbox.iter().all(|e| e.sequence > high));
    }

    #[test]
    fn the_durability_warning_is_logged_only_when_it_first_appears() {
        let dir = tempfile::tempdir().unwrap();
        let mut durable = Durable::open(dir.path().join("agent-state.json")).unwrap();
        let bump = |durable: &mut Durable| {
            durable
                .edit(|d| {
                    d.next_sequence += 1;
                    Ok(())
                })
                .unwrap();
            durable.last_log.take()
        };
        let fault = crate::DirectorySyncFault::inject(libc::EIO);
        assert_eq!(
            bump(&mut durable),
            Some(true),
            "first landed-unsynced save logs"
        );
        assert_eq!(bump(&mut durable), None, "repeats stay quiet");
        assert_eq!(bump(&mut durable), None);
        drop(fault);
        assert_eq!(bump(&mut durable), Some(false), "clearing is logged once");
        assert_eq!(bump(&mut durable), None);
    }

    #[tokio::test]
    async fn answer_fetched_during_wake_probe_does_not_receive_input() {
        let dir = tempfile::tempdir().unwrap();
        let (mcp, run, token, ids) = wake_fixture(dir.path(), true).await;
        let worker = mcp.clone();
        let wake = tokio::spawn(async move {
            worker.wake().await;
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while !dir.path().join("entered").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        for id in ids {
            mcp.agent(
                &token,
                Request::WaitAnswer {
                    run_id: run.id.clone(),
                    question_id: id.clone(),
                    wait_ms: 0,
                },
            )
            .await
            .unwrap();
            mcp.agent(
                &token,
                Request::AckDelivery {
                    run_id: run.id.clone(),
                    question_id: id,
                },
            )
            .await
            .unwrap();
        }
        std::fs::write(dir.path().join("release"), "go").unwrap();
        wake.await.unwrap();
        assert!(
            !dir.path().join("prompts").exists(),
            "delivered answers still received wake input"
        );
    }

    #[test]
    fn idle_execution_host_sync_does_not_write_state() {
        let dir = tempfile::tempdir().unwrap();
        let mcp = RemoteMcp::open(
            dir.path(),
            &dir.path().join("s.sock"),
            HerdrClient::new("missing", "demo"),
        )
        .unwrap();
        let path = dir.path().join("agent-state.json");
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        // Any attempted atomic save now fails; a read-only sync must still work.
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        for _ in 0..3 {
            assert!(mcp.sync(&[], &[], 0).unwrap().events.is_empty());
        }
        assert_eq!(std::fs::metadata(path).unwrap().modified().unwrap(), before);
    }

    #[tokio::test]
    async fn rejected_remote_answers_receipt_and_leave_valid_traffic_flowing() {
        for bad in ["unknown", "empty", "overlong"] {
            let dir = tempfile::tempdir().unwrap();
            let (run, _) = runs(dir.path());
            let mcp = RemoteMcp::open(
                dir.path(),
                &dir.path().join("s.sock"),
                HerdrClient::new("missing", "demo"),
            )
            .unwrap();
            mcp.prepare(run.clone()).unwrap();
            let token = mcp.store.lock().unwrap().data.channels[&run.id]
                .token
                .clone();
            let mut ids = vec![];
            for i in 0..2 {
                let reply = mcp
                    .agent(
                        &token,
                        Request::AskQuestion {
                            run_id: run.id.clone(),
                            text: format!("Question {i}?"),
                            choices: vec![],
                        },
                    )
                    .await
                    .unwrap();
                ids.push(reply["question"]["id"].as_str().unwrap().to_owned());
            }
            let invalid = RemoteAnswer {
                batch_id: None,
                note: None,
                shared_note: None,
                run_id: run.id.clone(),
                question_id: if bad == "unknown" {
                    "missing".into()
                } else {
                    ids[0].clone()
                },
                answer: match bad {
                    "empty" => " ".into(),
                    "overlong" => "x".repeat(4001),
                    _ => "no".into(),
                },
            };
            let valid = RemoteAnswer {
                run_id: run.id.clone(),
                question_id: ids[1].clone(),
                answer: "accepted".into(),
                batch_id: None,
                note: None,
                shared_note: None,
            };
            let result = mcp.sync(&[], &[invalid.clone(), valid], 0).expect(bad);
            assert_eq!(
                result.answer_receipts,
                vec![invalid.question_id, ids[1].clone()]
            );
            assert_eq!(result.events.len(), 2);
            let reply = mcp
                .agent(
                    &token,
                    Request::WaitAnswer {
                        run_id: run.id.clone(),
                        question_id: ids[1].clone(),
                        wait_ms: 0,
                    },
                )
                .await
                .unwrap();
            assert_eq!(reply["question"]["answer"], "accepted");
        }
    }

    #[tokio::test]
    async fn a_relayed_withdrawal_returns_an_answer_this_host_has_not_seen() {
        let dir = tempfile::tempdir().unwrap();
        let (run, _) = runs(dir.path());
        let mcp = Arc::new(
            RemoteMcp::open(
                dir.path(),
                &dir.path().join("s.sock"),
                HerdrClient::new("missing", "demo"),
            )
            .unwrap(),
        );
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let asked = mcp
            .agent(
                &token,
                Request::AskQuestion {
                    run_id: run.id.clone(),
                    text: "Ship it?".into(),
                    choices: vec![],
                },
            )
            .await
            .unwrap();
        let mut settled: Question = serde_json::from_value(asked["question"].clone()).unwrap();
        let relays = HubRelays {
            withdrawals: true,
            ..HubRelays::default()
        };
        mcp.hub_relay(relays, vec![]).unwrap();
        let withdrawal = tokio::spawn({
            let (mcp, token) = (mcp.clone(), token.clone());
            let request = Request::Withdraw {
                run_id: run.id.clone(),
                target: WithdrawTarget::Question(settled.id.clone()),
            };
            async move { mcp.agent(&token, request).await }
        });
        let request_id = loop {
            let queued = mcp.sync(&[], &[], 0).unwrap().events;
            if let Some(id) = queued.iter().find_map(|e| e.payload.relay_id()) {
                break id.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        settled.answer = Some("yes".into());
        settled.status = QuestionStatus::AnswerSaved;
        mcp.hub_relay(
            relays,
            vec![RelayReply {
                request_id,
                outcome: Ok(json!({"questions":[settled]})),
            }],
        )
        .unwrap();
        let reply = withdrawal.await.unwrap().unwrap();
        assert_eq!(reply["questions"][0]["answer"], "yes");
        mcp.agent(
            &token,
            Request::AckDelivery {
                run_id: run.id.clone(),
                question_id: settled.id.clone(),
            },
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_remote_answer_outside_the_choices_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let (run, _) = runs(dir.path());
        let mcp = RemoteMcp::open(
            dir.path(),
            &dir.path().join("s.sock"),
            HerdrClient::new("missing", "demo"),
        )
        .unwrap();
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let reply = mcp
            .agent(
                &token,
                Request::AskQuestion {
                    run_id: run.id.clone(),
                    text: "Ship it?".into(),
                    choices: vec!["yes".into()],
                },
            )
            .await
            .unwrap();
        let answer = RemoteAnswer {
            run_id: run.id.clone(),
            question_id: reply["question"]["id"].as_str().unwrap().to_owned(),
            answer: "after the release".into(),
            batch_id: None,
            note: None,
            shared_note: None,
        };
        mcp.sync(&[], &[answer], 0).unwrap();
        assert_eq!(
            mcp.store.lock().unwrap().data.questions[0]
                .answer
                .as_deref(),
            Some("after the release")
        );
    }

    #[tokio::test]
    async fn answer_for_run_with_changed_herdr_target_is_receipted_and_batch_continues() {
        let dir = tempfile::tempdir().unwrap();
        let (old, live) = runs(dir.path());
        let mcp = RemoteMcp::open(
            dir.path(),
            &dir.path().join("s.sock"),
            HerdrClient::new("missing", "demo"),
        )
        .unwrap();
        mcp.prepare(old.clone()).unwrap();
        mcp.prepare(live.clone()).unwrap();
        let mut ids = vec![];
        for r in [&old, &live] {
            let token = mcp.store.lock().unwrap().data.channels[&r.id].token.clone();
            let reply = mcp
                .agent(
                    &token,
                    Request::AskQuestion {
                        run_id: r.id.clone(),
                        text: "Q?".into(),
                        choices: vec![],
                    },
                )
                .await
                .unwrap();
            ids.push(reply["question"]["id"].as_str().unwrap().to_owned());
        }
        mcp.store
            .lock()
            .unwrap()
            .edit(|d| {
                d.channels.get_mut(&old.id).unwrap().run.herdr_target =
                    Some(crate::herdr::HerdrTarget::tui("old-session"));
                Ok(())
            })
            .unwrap();
        let batch = [
            RemoteAnswer {
                run_id: old.id.clone(),
                question_id: ids[0].clone(),
                answer: "stale".into(),
                batch_id: None,
                note: None,
                shared_note: None,
            },
            RemoteAnswer {
                run_id: live.id.clone(),
                question_id: ids[1].clone(),
                answer: "fresh".into(),
                batch_id: None,
                note: None,
                shared_note: None,
            },
        ];
        for _ in 0..2 {
            let result = mcp.sync(&[], &batch, 0).expect("batch must not fail");
            assert_eq!(result.answer_receipts, ids);
        }
        let d = &mcp.store.lock().unwrap().data;
        assert_eq!(d.questions[0].answer, None);
        assert_eq!(d.questions[1].answer.as_deref(), Some("fresh"));
    }

    fn landed_fixture(dir: &Path) -> (RemoteMcp, Run, String) {
        let (run, _) = runs(dir);
        let mcp = RemoteMcp::open(
            dir,
            &dir.join("spoke.sock"),
            HerdrClient::new("missing", "demo"),
        )
        .unwrap();
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        (mcp, run, token)
    }

    fn ask(run: &Run, text: &str) -> Request {
        Request::AskQuestion {
            run_id: run.id.clone(),
            text: text.into(),
            choices: vec![],
        }
    }

    #[tokio::test]
    async fn a_question_whose_save_landed_unsynced_is_answered_once_and_not_duplicated() {
        let dir = tempfile::tempdir().unwrap();
        let (mcp, run, token) = landed_fixture(dir.path());
        let asked = {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            mcp.agent(&token, ask(&run, "Which?")).await
        };
        let asked = asked.expect("the question is durable, so the agent is told so");
        let id = asked["question"]["id"].as_str().unwrap().to_string();
        assert!(mcp.durability_warning().is_some());
        // The agent has no reason to ask again; memory and disk agree on one question.
        let reopened = Durable::open(dir.path().join("agent-state.json")).unwrap();
        assert_eq!(reopened.data.questions.len(), 1);
        assert_eq!(reopened.data.questions[0].id, id);
        assert_eq!(mcp.store.lock().unwrap().data.questions.len(), 1);
        // A later clean save clears the warning.
        mcp.agent(&token, ask(&run, "Next?")).await.unwrap();
        assert!(mcp.durability_warning().is_none());
        assert_eq!(mcp.store.lock().unwrap().data.questions.len(), 2);
    }

    #[tokio::test]
    async fn retiring_a_run_whose_save_landed_unsynced_revokes_it_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let (mcp, run, token) = landed_fixture(dir.path());
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            mcp.retire(std::slice::from_ref(&run.id)).await.unwrap();
        }
        assert!(mcp.durability_warning().is_some());
        assert!(mcp
            .store
            .lock()
            .unwrap()
            .data
            .retired_runs
            .contains(&run.id));
        assert!(mcp.agent(&token, ask(&run, "late")).await.is_err());
        assert!(mcp.prepare(run.clone()).is_err());
    }

    #[tokio::test]
    async fn a_wake_outcome_stays_submitted_when_its_save_landed_unsynced() {
        let dir = tempfile::tempdir().unwrap();
        let (mcp, run, token) = landed_fixture(dir.path());
        let asked = mcp.agent(&token, ask(&run, "Which?")).await.unwrap();
        let id = asked["question"]["id"].as_str().unwrap().to_string();
        let set = |outcome| {
            mcp.store.lock().unwrap().edit(|d| {
                d.questions
                    .iter_mut()
                    .find(|q| q.id == id)
                    .unwrap()
                    .wake_outcome = Some(outcome);
                Ok(())
            })
        };
        set(InputOutcome::Sending).unwrap();
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            set(InputOutcome::Submitted).unwrap();
        }
        let in_memory = mcp.store.lock().unwrap().data.questions[0].wake_outcome;
        assert_eq!(in_memory, Some(InputOutcome::Submitted));
        let on_disk = Durable::open(dir.path().join("agent-state.json")).unwrap();
        assert_eq!(on_disk.data.questions[0].wake_outcome, in_memory);
    }

    #[tokio::test]
    async fn input_waiting_behind_typing_into_the_same_pane_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mcp = Arc::new(
            RemoteMcp::open(
                dir.path(),
                &dir.path().join("s.sock"),
                HerdrClient::new("herdr-unused", "none"),
            )
            .unwrap(),
        );
        let mut typing = mcp.input.lock().await;
        let waiting = tokio::spawn({
            let mcp = mcp.clone();
            async move {
                mcp.pane_input("w1:p1", "claude", "identity", "y", &[])
                    .await
            }
        });
        tokio::task::yield_now().await;
        typing.insert("w1:p1".into(), std::time::Instant::now());
        drop(typing);
        let error = waiting.await.unwrap().unwrap_err();
        assert_eq!(error.kind, "refused");
        assert!(error.message.contains("typing"), "{error:?}");

        let _typing = mcp.input.lock().await;
        let error = mcp
            .pane_input("w1:p1", "claude", "identity", "y", &[])
            .await
            .unwrap_err();
        assert!(error.message.contains("nothing was sent"), "{error:?}");
    }

    #[tokio::test]
    async fn retirement_is_durable_idempotent_and_rejects_racing_or_replayed_capabilities() {
        let dir = tempfile::tempdir().unwrap();
        let (run, other) = runs(dir.path());
        let open = || {
            RemoteMcp::open(
                dir.path(),
                &dir.path().join("spoke.sock"),
                HerdrClient::new("missing", "demo"),
            )
            .unwrap()
        };
        let mcp = open();
        mcp.prepare(run.clone()).unwrap();
        mcp.prepare(other.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let other_token = mcp.store.lock().unwrap().data.channels[&other.id]
            .token
            .clone();
        let status = |id: &str| Request::ReportStatus {
            parts: None,
            completion_outcome: None,
            ticket_gate: None,
            run_id: id.into(),
            message: "private payload".into(),
            completed: false,
        };
        mcp.agent(&token, status(&run.id)).await.unwrap();
        mcp.agent(
            &token,
            Request::AskQuestion {
                run_id: run.id.clone(),
                text: "private question".into(),
                choices: vec![],
            },
        )
        .await
        .unwrap();
        let batch = mcp
            .agent(
                &token,
                Request::AskQuestionBatch {
                    run_id: run.id.clone(),
                    request_id: "private-batch".into(),
                    questions: vec![crate::state::BatchQuestionInput {
                        text: "private batch question".into(),
                        choices: vec![],
                        recommendation: None,
                    }],
                },
            )
            .await
            .unwrap();
        let batch_id = batch["view"]["batch"]["id"].as_str().unwrap().to_string();
        let before = mcp.sync(&[], &[], 0).unwrap().events;
        let tmp = dir.path().join("agent-state.json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        assert!(mcp.retire(std::slice::from_ref(&run.id)).await.is_err());
        assert_eq!(
            mcp.sync(&[], &[], 0).unwrap().events,
            before,
            "read-only replay remains available after failed retirement"
        );
        std::fs::remove_dir(&tmp).unwrap();
        assert_eq!(
            mcp.sync(&[], &[], 0).unwrap().events,
            before,
            "failed retirement loses no reports"
        );
        mcp.retire(std::slice::from_ref(&run.id)).await.unwrap();
        // A lost retirement reply leads to the same exact idempotent purge.
        mcp.retire(std::slice::from_ref(&run.id)).await.unwrap();
        assert!(mcp.agent(&token, status(&run.id)).await.is_err());
        assert!(mcp.prepare(run.clone()).is_err());
        assert!(mcp.sync(&[], &[], 0).unwrap().events.is_empty());
        assert!(mcp.store.lock().unwrap().data.questions.is_empty());
        assert!(mcp.store.lock().unwrap().data.question_batches.is_empty());
        assert!(mcp
            .agent(
                &token,
                Request::GetQuestionBatch {
                    run_id: run.id.clone(),
                    batch_id
                }
            )
            .await
            .is_err());
        assert!(
            mcp.store
                .lock()
                .unwrap()
                .edit(|d| {
                    event(
                        d,
                        &run.id,
                        RemotePayload::Status {
                            parts: None,
                            completion_outcome: None,
                            ticket_gate: None,
                            message: "raced report".into(),
                            completed: false,
                        },
                    );
                    Ok(())
                })
                .is_err(),
            "in-flight token validation cannot enqueue after retirement"
        );
        mcp.agent(&other_token, status(&other.id)).await.unwrap();
        drop(mcp);
        let mcp = open();
        assert!(mcp.prepare(run.clone()).is_err());
        assert!(mcp.agent(&token, status(&run.id)).await.is_err());
        assert_eq!(
            mcp.sync(&[], &[], 0).unwrap().events.len(),
            1,
            "other run remains intact"
        );
        let persisted = std::fs::read_to_string(dir.path().join("agent-state.json")).unwrap();
        assert!(!persisted.contains("private question"));
        assert!(!persisted.contains("private batch question"));
        assert!(!persisted.contains("raced report"));
    }

    #[test]
    fn auto_close_legacy_status_wire_hash_and_accepted_receipt_stay_compatible() {
        // Original pre-upgrade outbox wire shape, including the sender's timestamp/identity.
        let original = json!({"sequence":1,"id":"legacy-status","run_id":"legacy-run","emitted_ms":17,
            "payload":{"kind":"status","completed":true,"message":"Finished"},
            "instance":{"pane_id":"pane","terminal_id":"terminal","agent_session":"conversation"}});
        let canonical_hash = |value: &Value| {
            ring::digest::digest(&ring::digest::SHA256, &serde_json::to_vec(value).unwrap())
                .as_ref()
                .to_vec()
        };
        let accepted_hash = canonical_hash(&original);
        let upgraded: RemoteEvent = serde_json::from_value(original.clone()).unwrap();
        let serialized = serde_json::to_value(&upgraded).unwrap();
        assert_eq!(
            serialized, original,
            "absent optional outcome must stay omitted on the wire"
        );
        assert_eq!(
            canonical_hash(&serialized),
            accepted_hash,
            "legacy accepted canonical payload stays identical"
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.json");
        let mut store = crate::state::Store::open(&path).unwrap();
        store
            .data
            .remote_event_ids
            .insert("spoke:legacy-status".into());
        store.save().unwrap();
        drop(store);
        let mut store = crate::state::Store::open(&path).unwrap();
        store
            .apply_remote_event("linux", "spoke", "demo", &upgraded)
            .unwrap();
        assert!(
            store.data.runs.is_empty(),
            "accepted legacy retry remains a no-op without resurrecting a run"
        );
        let mut explicit = serialized;
        explicit["payload"]["completion_outcome"] = json!("succeeded");
        assert_ne!(
            canonical_hash(&explicit),
            accepted_hash,
            "adding explicit evidence changes the immutable payload"
        );
        let request: Request = serde_json::from_value(json!({"op":"report_status","run_id":"legacy-run","message":"Finished","completed":true})).unwrap();
        assert!(serde_json::to_value(request)
            .unwrap()
            .get("completion_outcome")
            .is_none());
    }

    #[tokio::test]
    async fn batch_outbox_restart_reconnect_notes_scope_and_exact_replay() {
        use crate::state::{
            BatchAnswer, BatchQuestionInput, BatchSubmission, QuestionBatchView, Store,
        };
        let hub_dir = tempfile::tempdir().unwrap();
        let spoke_dir = tempfile::tempdir().unwrap();
        let (run, other) = runs(hub_dir.path());
        let mut hub = Store::open(hub_dir.path().join("hub.json")).unwrap();
        let run = hub
            .update_run(&run.id, |r| {
                r.host = "linux".into();
                r.spoke_id = Some("spoke".into());
                r.status = RunStatus::Running;
            })
            .unwrap();
        let open = || {
            RemoteMcp::open(
                spoke_dir.path(),
                &spoke_dir.path().join("spoke.sock"),
                HerdrClient::new("missing", "demo"),
            )
            .unwrap()
        };
        let mcp = open();
        mcp.prepare(run.clone()).unwrap();
        mcp.prepare(other.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let request = || Request::AskQuestionBatch {
            run_id: run.id.clone(),
            request_id: "ask-1".into(),
            questions: vec![
                BatchQuestionInput {
                    text: "Question one".into(),
                    choices: vec!["a".into(), "b".into()],
                    recommendation: Some("a".into()),
                },
                BatchQuestionInput {
                    text: "Question two".into(),
                    choices: vec![],
                    recommendation: None,
                },
            ],
        };
        let result = mcp.agent(&token, request()).await.unwrap();
        let view: QuestionBatchView = serde_json::from_value(result["view"].clone()).unwrap();
        drop(mcp);
        let mcp = open();
        let result = mcp.agent(&token, request()).await.unwrap();
        assert_eq!(result["view"]["batch"]["id"], view.batch.id);
        assert!(mcp
            .agent(
                &token,
                Request::GetQuestionBatch {
                    run_id: other.id,
                    batch_id: view.batch.id.clone()
                }
            )
            .await
            .is_err());
        let events = mcp.sync(&[], &[], 0).unwrap().events;
        assert_eq!(events.len(), 1);
        hub.apply_remote_event("linux", "spoke", "demo", &events[0])
            .unwrap();
        hub.apply_remote_event("linux", "spoke", "demo", &events[0])
            .unwrap();
        assert_eq!(hub.data.questions.len(), 2);
        assert_eq!(hub.data.question_batches.len(), 1);
        let input = BatchSubmission {
            request_id: "save-1".into(),
            version: 1,
            answers: vec![BatchAnswer {
                question_id: view.questions[0].id.clone(),
                answer: "b".into(),
                note: Some("individual".into()),
            }],
            shared_note: Some("shared".into()),
        };
        assert!(
            mcp.agent(
                &token,
                Request::AnswerQuestionBatch {
                    batch_id: view.batch.id.clone(),
                    submission: input.clone()
                }
            )
            .await
            .is_err(),
            "Run capability cannot invoke owner batch saves"
        );
        let saved = hub
            .answer_question_batch(&view.batch.id, input.clone())
            .unwrap();
        let q = &saved.questions[0];
        let answer = RemoteAnswer {
            run_id: run.id.clone(),
            question_id: q.id.clone(),
            answer: q.answer.clone().unwrap(),
            batch_id: q.batch_id.clone(),
            note: q.note.clone(),
            shared_note: q.shared_note.clone(),
        };
        let received = mcp.sync(&[], std::slice::from_ref(&answer), 0).unwrap();
        assert_eq!(received.answer_receipts, vec![q.id.clone()]);
        mcp.sync(&[], std::slice::from_ref(&answer), 0).unwrap();
        drop(mcp);
        let mcp = open();
        let result = mcp
            .agent(
                &token,
                Request::GetQuestionBatch {
                    run_id: run.id.clone(),
                    batch_id: view.batch.id.clone(),
                },
            )
            .await
            .unwrap();
        assert_eq!(result["view"]["questions"][0]["note"], "individual");
        assert_eq!(result["view"]["questions"][0]["shared_note"], "shared");
        assert_eq!(result["view"]["questions"][1]["status"], "waiting");
        mcp.agent(
            &token,
            Request::AckDelivery {
                run_id: run.id.clone(),
                question_id: q.id.clone(),
            },
        )
        .await
        .unwrap();
        let events = mcp.sync(&[], &[], 0).unwrap().events;
        for e in &events {
            hub.apply_remote_event("linux", "spoke", "demo", e).unwrap();
        }
        assert_eq!(
            hub.question(&q.id).unwrap().status,
            QuestionStatus::Delivered
        );
        assert_eq!(
            hub.question(&view.questions[1].id).unwrap().status,
            QuestionStatus::Waiting
        );
        assert!(hub
            .data
            .archive_warning_codes(&run.id)
            .contains(&"open_question".to_string()));
        assert_eq!(
            hub.answer_question_batch(&view.batch.id, input)
                .unwrap()
                .questions[0]
                .status,
            QuestionStatus::Delivered
        );
    }

    #[tokio::test]
    async fn explicit_completion_survives_remote_queue_restart_and_replay() {
        let hub_dir = tempfile::tempdir().unwrap();
        let spoke_dir = tempfile::tempdir().unwrap();
        let (run, _) = runs(hub_dir.path());
        let mut hub = crate::state::Store::open(hub_dir.path().join("hub.json")).unwrap();
        let run = hub
            .update_run(&run.id, |r| {
                r.host = "linux".into();
                r.spoke_id = Some("spoke".into());
                r.status = RunStatus::Running;
                r.pane_id = Some("pane".into());
                r.terminal_id = Some("terminal".into());
                r.agent_session = Some("conversation".into());
            })
            .unwrap();
        let open = || {
            RemoteMcp::open(
                spoke_dir.path(),
                &spoke_dir.path().join("spoke.sock"),
                HerdrClient::new("missing", "demo"),
            )
            .unwrap()
        };
        let mcp = open();
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        mcp.agent(
            &token,
            Request::ReportStatus {
                parts: None,
                completion_outcome: Some(crate::state::CompletionOutcome::Succeeded),
                ticket_gate: None,
                run_id: run.id.clone(),
                message: "Finished".into(),
                completed: true,
            },
        )
        .await
        .unwrap();
        drop(mcp);
        let mcp = open();
        let events = mcp.sync(&[], &[], 0).unwrap().events;
        assert_eq!(events.len(), 1);
        hub.apply_remote_event("linux", "spoke", "demo", &events[0])
            .unwrap();
        let completed = hub.data.runs[0].completed_ms;
        assert!(completed.is_some());
        assert!(hub.data.runs[0].successfully_completed());
        drop(hub);
        let mut hub = crate::state::Store::open(hub_dir.path().join("hub.json")).unwrap();
        assert!(hub.data.runs[0].successfully_completed());
        mcp.agent(
            &token,
            Request::ReportStatus {
                parts: None,
                completion_outcome: None,
                ticket_gate: None,
                run_id: run.id.clone(),
                message: "Follow-up".into(),
                completed: false,
            },
        )
        .await
        .unwrap();
        let events = mcp.sync(&[], &[], 0).unwrap().events;
        hub.apply_remote_event("linux", "spoke", "demo", &events[1])
            .unwrap();
        hub.apply_remote_event("linux", "spoke", "demo", &events[0])
            .unwrap();
        assert_eq!(
            hub.data.runs[0].completed_ms, None,
            "old replay cannot restore completion"
        );
        assert!(hub.data.runs[0].completion_outcome.is_none());
        assert!(hub.data.runs[0].completion_identity.is_none());
        let mut delayed = events[0].clone();
        delayed.id = "unseen-delayed-success".into();
        delayed.emitted_ms = events[1].emitted_ms.saturating_sub(1);
        hub.apply_remote_event("linux", "spoke", "demo", &delayed)
            .unwrap();
        assert!(
            hub.data.runs[0].completed_ms.is_none(),
            "unseen older success cannot replace newer progress"
        );
        let mut unverified = events[0].clone();
        unverified.emitted_ms = events[1].emitted_ms + 1;
        unverified.id = "legacy-unbound-success".into();
        unverified.instance = None;
        hub.apply_remote_event("linux", "spoke", "demo", &unverified)
            .unwrap();
        assert!(
            !hub.data.runs[0].successfully_completed(),
            "legacy remote identity cannot attest current success"
        );
        let legacy: RemotePayload =
            serde_json::from_value(json!({"kind":"status","message":"old client"})).unwrap();
        assert!(matches!(
            legacy,
            RemotePayload::Status {
                completion_outcome: None,
                completed: false,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn exact_file_report_retry_keeps_its_first_durable_observation() {
        use crate::artifacts::ArtifactReference;
        let dir = tempfile::tempdir().unwrap();
        let (run, _) = runs(dir.path());
        let mcp = RemoteMcp::open(
            dir.path(),
            &dir.path().join("spoke.sock"),
            HerdrClient::new("missing-herdr", "demo"),
        )
        .unwrap();
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let a = dir.path().join("a.md");
        let b = dir.path().join("b.md");
        let alias = dir.path().join("current.md");
        std::fs::write(&a, "A").unwrap();
        std::fs::write(&b, "B").unwrap();
        std::os::unix::fs::symlink(&a, &alias).unwrap();
        let request = || Request::ReportArtifact {
            declared_type: None,
            type_detection: None,
            run_id: run.id.clone(),
            report_id: "doc".into(),
            reference: ArtifactReference::File {
                host: "local".into(),
                path: alias.to_str().unwrap().into(),
            },
            group: None,
            title: "Doc".into(),
            handoff: false,
        };
        mcp.agent(&token, request()).await.unwrap();
        let first = mcp.sync(&[], &[], 0).unwrap().events;
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&b, &alias).unwrap();
        mcp.agent(&token, request()).await.unwrap();
        assert_eq!(
            mcp.sync(&[], &[], 0).unwrap().events,
            first,
            "exact retry enqueued a changed file observation"
        );
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&alias, &alias).unwrap();
        assert_eq!(mcp.agent(&token, request()).await.unwrap()["queued"], true);
        assert_eq!(mcp.sync(&[], &[], 0).unwrap().events, first);
    }

    #[tokio::test]
    async fn differing_re_answer_writes_bounded_conflict_record_but_replay_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let (run, _) = runs(dir.path());
        let mcp = RemoteMcp::open(
            dir.path(),
            &dir.path().join("spoke.sock"),
            HerdrClient::new("missing", "demo"),
        )
        .unwrap();
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let result = mcp
            .agent(
                &token,
                Request::AskQuestion {
                    run_id: run.id.clone(),
                    text: "First?".into(),
                    choices: vec![],
                },
            )
            .await
            .unwrap();
        let id = result["question"]["id"].as_str().unwrap().to_owned();
        let answer = |text: &str| RemoteAnswer {
            batch_id: None,
            note: None,
            shared_note: None,
            run_id: run.id.clone(),
            question_id: id.clone(),
            answer: text.into(),
        };
        let path = dir.path().join("answer-conflicts.jsonl");
        mcp.sync(&[], &[answer("SECRET-A")], 0).unwrap();
        mcp.sync(&[], &[answer("SECRET-A")], 0).unwrap();
        assert!(!path.exists(), "identical replay wrote a conflict record");
        let result = mcp.sync(&[], &[answer("SECRET-B")], 0).unwrap();
        assert_eq!(result.answer_receipts, std::slice::from_ref(&id));
        mcp.sync(&[], &[answer("SECRET-C")], 0).unwrap();
        let raw = std::fs::read_to_string(&path).expect("no conflict record written");
        assert!(!raw.contains("SECRET"), "record holds answer text");
        let lines: Vec<Value> = raw
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 1, "one record per question");
        assert_eq!(lines[0]["question_id"], id);
        assert_eq!(lines[0]["run_id"], run.id);
        assert!(lines[0]["answered_ms"].as_u64().unwrap() > 0);
        assert!(lines[0]["conflict_ms"].as_u64() >= lines[0]["answered_ms"].as_u64());
        let result = mcp
            .agent(
                &token,
                Request::WaitAnswer {
                    run_id: run.id.clone(),
                    question_id: id.clone(),
                    wait_ms: 0,
                },
            )
            .await
            .unwrap();
        assert_eq!(result["question"]["answer"], "SECRET-A");
    }

    #[tokio::test]
    async fn conflicting_receipted_answer_does_not_block_sync_batch() {
        let dir = tempfile::tempdir().unwrap();
        let (run, _) = runs(dir.path());
        let mcp = RemoteMcp::open(
            dir.path(),
            &dir.path().join("spoke.sock"),
            HerdrClient::new("missing", "demo"),
        )
        .unwrap();
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let mut ids = vec![];
        for text in ["First?", "Second?"] {
            let result = mcp
                .agent(
                    &token,
                    Request::AskQuestion {
                        run_id: run.id.clone(),
                        text: text.into(),
                        choices: vec![],
                    },
                )
                .await
                .unwrap();
            ids.push(result["question"]["id"].as_str().unwrap().to_owned());
        }
        let answer = |index: usize, text: &str| RemoteAnswer {
            batch_id: None,
            note: None,
            shared_note: None,
            run_id: run.id.clone(),
            question_id: ids[index].clone(),
            answer: text.into(),
        };
        mcp.sync(&[], &[answer(0, "A")], 0).unwrap();
        let events = mcp.sync(&[], &[], 0).unwrap().events;
        let acks: Vec<_> = events.iter().map(|e| e.id.clone()).collect();
        let result = mcp
            .sync(&acks, &[answer(0, "B"), answer(1, "C")], 0)
            .unwrap();
        assert_eq!(result.answer_receipts, ids);
        assert!(result.events.is_empty());
        for (index, expected) in ["A", "C"].iter().enumerate() {
            let result = mcp
                .agent(
                    &token,
                    Request::WaitAnswer {
                        run_id: run.id.clone(),
                        question_id: ids[index].clone(),
                        wait_ms: 0,
                    },
                )
                .await
                .unwrap();
            assert_eq!(result["question"]["answer"], *expected);
        }
        assert!(mcp.sync(&[], &[], 0).unwrap().events.is_empty());
    }

    #[tokio::test]
    async fn invalid_offline_reports_never_change_durable_state_or_outbox() {
        let dir = tempfile::tempdir().unwrap();
        let (run, _) = runs(dir.path());
        let open = || {
            RemoteMcp::open(
                dir.path(),
                &dir.path().join("spoke.sock"),
                HerdrClient::new("missing-herdr", "demo"),
            )
            .unwrap()
        };
        let mcp = open();
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let doc = json!({"op":"report_artifact","run_id":run.id,"report_id":"doc","reference":{"kind":"url","url":"https://example.test/doc"},"group":"doc","title":"Doc","handoff":false});
        let push = json!({"op":"report_push","run_id":run.id,"report_id":"push","repository":"example/repo","reference":"refs/heads/feature","sha":null});
        let mut invalid = vec![];
        for url in [
            "https://secret:credential@example.test/doc",
            "ftp://example.test/doc",
            "not a URL",
            "https://github.com/example/repo/pull/0",
            "https://github.com/example/repo/pull/nope",
        ] {
            let mut r = doc.clone();
            r["reference"]["url"] = json!(url);
            invalid.push(r);
        }
        for id in [String::new(), "bad\nID".into(), "x".repeat(201)] {
            let mut r = doc.clone();
            r["report_id"] = json!(id);
            invalid.push(r);
        }
        for title in ["bad\nTitle".to_string(), "x".repeat(301)] {
            let mut r = doc.clone();
            r["title"] = json!(title);
            invalid.push(r);
        }
        let mut r = doc.clone();
        r["handoff"] = json!(true);
        invalid.push(r);
        let mut r = doc.clone();
        r["group"] = json!("pr");
        invalid.push(r);
        for reference in [
            json!({"kind":"file","host":"local","path":"relative.md"}),
            json!({"kind":"file","host":"other","path":"/doc"}),
            json!({"kind":"execution_file","host":"local","path":"/doc","resolved_path":"/doc","access":"Available"}),
        ] {
            let mut r = doc.clone();
            r["reference"] = reference;
            invalid.push(r);
        }
        for (field, values) in [
            (
                "repository",
                vec![
                    "invalid",
                    "https://secret:credential@github.com/example/repo",
                ],
            ),
            (
                "reference",
                vec![
                    "feature",
                    "refs/heads/bad..ref",
                    "refs/heads/a.lock",
                    "refs/heads/a b",
                ],
            ),
            (
                "sha",
                vec!["abc", "x0123456789abcdef0123456789abcdef01234567"],
            ),
            ("report_id", vec!["", "bad\nID"]),
        ] {
            for value in values {
                let mut r = push.clone();
                r[field] = json!(value);
                invalid.push(r);
            }
        }
        let path = dir.path().join("agent-state.json");
        let before = std::fs::read(&path).unwrap();
        let state = serde_json::to_value(&mcp.store.lock().unwrap().data).unwrap();
        for raw in invalid {
            let request = serde_json::from_value(raw).unwrap();
            assert!(mcp.agent(&token, request).await.is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert_eq!(
                serde_json::to_value(&mcp.store.lock().unwrap().data).unwrap(),
                state
            );
        }
        mcp.agent(&token, serde_json::from_value(doc.clone()).unwrap())
            .await
            .unwrap();
        mcp.agent(&token, serde_json::from_value(push).unwrap())
            .await
            .unwrap();
        drop(mcp);
        let mcp = open();
        let persisted = std::fs::read(&path).unwrap();
        let mut changed = doc;
        changed["title"] = json!("Different payload");
        changed["report_id"] = json!(" doc ");
        assert!(mcp
            .agent(&token, serde_json::from_value(changed).unwrap())
            .await
            .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), persisted);
        assert_eq!(mcp.sync(&[], &[], 0).unwrap().events.len(), 2);
    }

    #[tokio::test]
    async fn artifact_handoff_and_optional_push_replay_with_execution_identity_and_privacy() {
        use crate::artifacts::{ArtifactIdentity, ArtifactReference};
        use crate::state::Store;
        let hub_dir = tempfile::tempdir().unwrap();
        let spoke_dir = tempfile::tempdir().unwrap();
        let (a, _) = runs(hub_dir.path());
        let hub_path = hub_dir.path().join("hub.json");
        let mut hub = Store::open(hub_path.clone()).unwrap();
        let run = hub.data.runs.iter_mut().find(|r| r.id == a.id).unwrap();
        run.host = "linux".into();
        run.spoke_id = Some("spoke".into());
        run.pane_id = Some("pane".into());
        run.terminal_id = Some("terminal".into());
        run.agent_session = Some("conversation".into());
        run.status = RunStatus::Running;
        let run = run.clone();
        hub.save().unwrap();
        let open = || {
            RemoteMcp::open(
                spoke_dir.path(),
                &spoke_dir.path().join("spoke.sock"),
                HerdrClient::new("missing-herdr", "demo"),
            )
            .unwrap()
        };
        let mcp = open();
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let file = spoke_dir.path().join("private-doc.md");
        std::fs::write(&file, "PRIVATE_DOCUMENT\nLabel: wayfinder:map\n").unwrap();
        let alias = spoke_dir.path().join("alias.md");
        std::os::unix::fs::symlink(&file, &alias).unwrap();
        let doc = Request::ReportArtifact {
            declared_type: Some(crate::artifacts::ArtifactType::Doc),
            type_detection: None,
            run_id: run.id.clone(),
            report_id: "doc-1".into(),
            reference: ArtifactReference::File {
                host: "local".into(),
                path: alias.to_string_lossy().into(),
            },
            group: None,
            title: "Doc".into(),
            handoff: false,
        };
        let pr = Request::ReportArtifact {
            declared_type: None,
            type_detection: None,
            run_id: run.id.clone(),
            report_id: "pr-1".into(),
            reference: ArtifactReference::Url {
                url: "https://github.com/example/repo/pull/1?PRIVATE_QUERY".into(),
            },
            group: None,
            title: "PR".into(),
            handoff: true,
        };
        let push = Request::ReportPush {
            run_id: run.id.clone(),
            report_id: "push-1".into(),
            repository: "example/repo".into(),
            reference: "refs/heads/feature".into(),
            sha: None,
        };
        for request in [doc, pr, push] {
            let result = mcp.agent(&token, request).await.unwrap();
            assert_eq!(result["queued"], true);
            assert!(result.get("artifact").is_none());
        }
        assert!(hub.data.artifact_data.artifacts.is_empty());
        let events = mcp.sync(&[], &[], 0).unwrap().events;
        assert_eq!(events.len(), 3);
        drop(mcp);
        let mcp = open();
        assert_eq!(events, mcp.sync(&[], &[], 0).unwrap().events);
        // Each binding mismatch and every owner operation fails before mutation.
        for field in [
            "pane",
            "terminal",
            "conversation",
            "host",
            "spoke",
            "run",
            "owner",
        ] {
            let mut bad = events[0].clone();
            bad.id = format!("invalid-{field}");
            let mut host = "linux";
            let mut spoke = "spoke";
            match field {
                "pane" => bad.instance.as_mut().unwrap().pane_id = "replacement".into(),
                "terminal" => bad.instance.as_mut().unwrap().terminal_id = "replacement".into(),
                "conversation" => {
                    bad.instance.as_mut().unwrap().agent_session = Some("replacement".into())
                }
                "host" => host = "replacement",
                "spoke" => spoke = "replacement",
                "run" => {
                    if let RemotePayload::Tool { request } = &mut bad.payload {
                        request["run_id"] = json!("other-run");
                    }
                }
                "owner" => {
                    bad.payload = RemotePayload::Tool {
                        request: serde_json::to_value(Request::CreateProject {
                            slug: None,
                            setup: Default::default(),
                            name: "Unauthorized".into(),
                        })
                        .unwrap(),
                    }
                }
                _ => unreachable!(),
            }
            let before = hub.data.clone();
            assert!(
                hub.apply_remote_event(host, spoke, "demo", &bad).is_err(),
                "accepted {field}"
            );
            assert_eq!(before, hub.data);
        }
        for e in &events {
            // The hub hears of the push long after the run reported it.
            let mut e = e.clone();
            e.emitted_ms = 5;
            hub.apply_remote_event("linux", "spoke", "demo", &e)
                .unwrap();
        }
        assert_eq!(hub.data.push_reports[0].reported_ms, 5);
        assert_eq!(hub.data.artifact_data.artifacts.len(), 2);
        assert_eq!(hub.data.artifact_data.reports.len(), 2);
        assert_eq!(hub.data.push_reports.len(), 1);
        assert!(hub.data.push_reports[0].sha.is_none());
        let file_artifact = hub
            .data
            .artifact_data
            .artifacts
            .iter()
            .find(|a| matches!(a.identity, ArtifactIdentity::File { .. }))
            .unwrap();
        assert_eq!(
            file_artifact.identity,
            ArtifactIdentity::File {
                host: "linux".into(),
                path: std::fs::canonicalize(&file)
                    .unwrap()
                    .to_string_lossy()
                    .into()
            }
        );
        assert_eq!(file_artifact.access, "Available");
        assert_eq!(
            file_artifact.classification.effective(),
            crate::artifacts::ArtifactType::Map
        );
        assert_eq!(
            file_artifact.classification.declared,
            Some(crate::artifacts::ArtifactType::Doc)
        );
        assert_eq!(
            file_artifact.classification.detected.as_ref().unwrap().host,
            "linux"
        );
        let handoff = hub.data.artifact_data.attention[0].clone();
        hub.acknowledge_artifact(&handoff.id).unwrap();
        let attached = hub
            .data
            .artifact_data
            .attachments
            .iter()
            .find(|a| a.artifact_id == handoff.artifact_id)
            .unwrap()
            .clone();
        hub.detach_artifact(&attached.id, attached.revision)
            .unwrap();
        // Lost transport acknowledgment: a distinct event replays the same report.
        let mut retry = events[1].clone();
        retry.id = "new-transport-id".into();
        hub.apply_remote_event("linux", "spoke", "demo", &retry)
            .unwrap();
        assert!(
            !hub.data
                .artifact_data
                .attachments
                .iter()
                .find(|a| a.id == attached.id)
                .unwrap()
                .active
        );
        drop(hub);
        let mut hub = Store::open(hub_path).unwrap();
        for e in &events {
            hub.apply_remote_event("linux", "spoke", "demo", e).unwrap();
        }
        assert_eq!(hub.data.artifact_data.reports.len(), 2);
        assert!(hub.data.artifact_data.attention[0]
            .acknowledged_ms
            .is_some());
        let ledger = std::fs::read_to_string(hub_dir.path().join("ledger.jsonl")).unwrap();
        assert!(!ledger.contains("PRIVATE_DOCUMENT"));
        assert!(!ledger.contains("PRIVATE_QUERY"));
        assert!(!ledger.contains(&token));
        let ledger_events: Vec<crate::ledger::LedgerEvent> = ledger
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            ledger_events
                .iter()
                .filter(|e| e.kind == "artifact_reported")
                .count(),
            2
        );
        assert_eq!(
            ledger_events
                .iter()
                .filter(|e| e.kind == "push_reported")
                .count(),
            1
        );
        let acks: Vec<_> = events.iter().map(|e| e.id.clone()).collect();
        mcp.sync(&acks, &[], 0).unwrap();
        assert!(mcp.sync(&[], &[], 0).unwrap().events.is_empty());
    }

    #[tokio::test]
    async fn bounded_replay_keeps_large_backlogs_and_receipts_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (run, _) = runs(dir.path());
        let open = || {
            RemoteMcp::open(
                dir.path(),
                &dir.path().join("spoke.sock"),
                HerdrClient::new("missing", "demo"),
            )
            .unwrap()
        };
        let mcp = open();
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let first = mcp
            .agent(
                &token,
                Request::AskQuestion {
                    run_id: run.id.clone(),
                    text: "seed".into(),
                    choices: vec![],
                },
            )
            .await
            .unwrap();
        let q: Question = serde_json::from_value(first["question"].clone()).unwrap();
        // More than one MiB in both directions, including an event the hub
        // cannot import. Cursor paging must retain it without starving the rest.
        mcp.store
            .lock()
            .unwrap()
            .edit(|d| {
                d.outbox.clear();
                d.questions.clear();
                for n in 0..300 {
                    let mut q = q.clone();
                    q.id = format!("question_{n}");
                    d.questions.push(q);
                    event(
                        d,
                        &run.id,
                        RemotePayload::Status {
                            parts: None,
                            completion_outcome: None,
                            ticket_gate: None,
                            completed: false,
                            message: "x".repeat(4000),
                        },
                    );
                }
                Ok(())
            })
            .unwrap();
        let answers: Vec<_> = (0..300)
            .map(|n| RemoteAnswer {
                batch_id: None,
                note: None,
                shared_note: None,
                run_id: run.id.clone(),
                question_id: format!("question_{n}"),
                answer: "a".repeat(4000),
            })
            .collect();
        assert!(serde_json::to_vec(&answers).unwrap().len() > 1 << 20);
        assert!(mcp.sync(&[], &answers, 0).is_err());
        let mut receipts = std::collections::BTreeSet::new();
        for batch in answers.chunks(SYNC_ITEMS) {
            let result = mcp.sync(&[], batch, 0).unwrap();
            assert!(serde_json::to_vec(&result).unwrap().len() <= SYNC_BYTES);
            receipts.extend(result.answer_receipts);
        }
        assert_eq!(receipts.len(), 300);
        let mut cursor = 0;
        let mut seen = std::collections::BTreeSet::new();
        let mut retained = None;
        loop {
            let result = mcp.sync(&[], &[], cursor).unwrap();
            assert!(serde_json::to_vec(&result).unwrap().len() <= SYNC_BYTES);
            let mut acks = vec![];
            for e in result.events {
                assert!(seen.insert(e.id.clone()));
                if retained.is_none() {
                    retained = Some(e.id);
                } else {
                    acks.push(e.id);
                }
            }
            mcp.sync(&acks, &[], cursor).unwrap();
            match result.next {
                Some(next) => {
                    assert!(next > cursor);
                    cursor = next;
                }
                None => break,
            }
        }
        assert_eq!(seen.len(), 300);
        drop(mcp);
        let mcp = open();
        assert_eq!(
            mcp.sync(&[], &[], 0).unwrap().events[0].id,
            retained.unwrap()
        );
        assert!(mcp
            .store
            .lock()
            .unwrap()
            .data
            .questions
            .iter()
            .all(|q| q.answer.as_deref() == Some("a".repeat(4000).as_str())));
        let next = mcp
            .agent(
                &token,
                Request::AskQuestion {
                    run_id: run.id.clone(),
                    text: "next question".into(),
                    choices: vec![],
                },
            )
            .await
            .unwrap();
        let id = next["question"]["id"].as_str().unwrap();
        let receipt = mcp
            .sync(
                &[],
                &[RemoteAnswer {
                    batch_id: None,
                    note: None,
                    shared_note: None,
                    run_id: run.id.clone(),
                    question_id: id.into(),
                    answer: "next answer".into(),
                }],
                0,
            )
            .unwrap();
        assert_eq!(receipt.answer_receipts, vec![id]);
        let result = mcp
            .agent(
                &token,
                Request::WaitAnswer {
                    run_id: run.id,
                    question_id: id.into(),
                    wait_ms: 0,
                },
            )
            .await
            .unwrap();
        assert_eq!(result["question"]["answer"], "next answer");
    }

    #[tokio::test]
    async fn remote_validators_accept_exactly_the_shared_text_limit() {
        let at = "a".repeat(MAX_TEXT);
        let over = "a".repeat(MAX_TEXT + 1);
        assert_eq!(text(&at, MAX_TEXT).unwrap(), at);
        assert!(text(&over, MAX_TEXT).is_err());
        assert!(text("  \n", MAX_TEXT).is_err());

        let dir = tempfile::tempdir().unwrap();
        let (run, _) = runs(dir.path());
        let mcp = RemoteMcp::open(
            dir.path(),
            &dir.path().join("spoke.sock"),
            HerdrClient::new("missing", "demo"),
        )
        .unwrap();
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let status = |message: &str| Request::ReportStatus {
            parts: None,
            completion_outcome: None,
            ticket_gate: None,
            completed: false,
            run_id: run.id.clone(),
            message: message.into(),
        };
        mcp.agent(&token, status(&at)).await.unwrap();
        assert!(mcp.agent(&token, status(&over)).await.is_err());
        assert_eq!(mcp.store.lock().unwrap().data.outbox.len(), 1);

        let mut ids = vec![];
        for n in 0..6 {
            let asked = mcp
                .agent(
                    &token,
                    Request::AskQuestion {
                        run_id: run.id.clone(),
                        text: format!("question {n}"),
                        choices: vec![],
                    },
                )
                .await
                .unwrap();
            ids.push(asked["question"]["id"].as_str().unwrap().to_string());
        }
        let answer =
            |id: &str, answer: &str, note: Option<&str>, shared: Option<&str>| RemoteAnswer {
                batch_id: None,
                note: note.map(Into::into),
                shared_note: shared.map(Into::into),
                run_id: run.id.clone(),
                question_id: id.into(),
                answer: answer.into(),
            };
        let rows = [
            answer(&ids[0], &at, None, None),
            answer(&ids[1], &over, None, None),
            answer(&ids[2], "ok", Some(&at), Some(&at)),
            answer(&ids[3], "ok", Some(&over), None),
            answer(&ids[4], "ok", None, Some(&over)),
            answer(&ids[5], "ok", Some("ok"), None),
        ];
        let receipt = mcp.sync(&[], &rows, 0).unwrap();
        assert_eq!(receipt.answer_receipts.len(), 6, "rejections are receipted");
        let saved = |id: &str| {
            mcp.store
                .lock()
                .unwrap()
                .data
                .questions
                .iter()
                .find(|q| q.id == id)
                .unwrap()
                .answer
                .clone()
        };
        assert_eq!(saved(&ids[0]), Some(at.clone()));
        assert_eq!(saved(&ids[1]), None);
        assert_eq!(saved(&ids[2]).as_deref(), Some("ok"));
        assert_eq!(saved(&ids[3]), None);
        assert_eq!(saved(&ids[4]), None);
        assert_eq!(saved(&ids[5]).as_deref(), Some("ok"));
    }

    /// The remote validators enforce the same single-question and status
    /// limits the schemas advertise.
    #[tokio::test]
    async fn remote_validators_enforce_the_single_question_schema_limits() {
        let tools = crate::mcp::tools();
        let schema = |name: &str| {
            tools
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == name)
                .unwrap()["inputSchema"]["properties"]
                .clone()
        };
        let n = |v: &Value| v.as_u64().expect("schema limit is a number") as usize;
        let single = schema("drover_ask_question");
        let question = n(&single["question"]["maxLength"]);
        let choice = n(&single["choices"]["items"]["maxLength"]);
        let choices = n(&single["choices"]["maxItems"]);
        let status = n(&schema("drover_report_status")["message"]["maxLength"]);

        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::state::Store::open(dir.path().join("hub.json")).unwrap();
        let project = store.create_project("P").unwrap();
        let workstream = store.create_workstream(&project.id, "W").unwrap();
        let run = store
            .create_run(&workstream.id, "claude", "/tmp", "demo")
            .unwrap();
        let mcp = RemoteMcp::open(
            dir.path(),
            &dir.path().join("spoke.sock"),
            HerdrClient::new("missing", "demo"),
        )
        .unwrap();
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let a = |len: usize| "a".repeat(len);
        let ask = |text: String, choices: Vec<String>| Request::AskQuestion {
            run_id: run.id.clone(),
            text,
            choices,
        };
        let distinct = |len: usize| (0..len).map(|i| format!("c{i}")).collect::<Vec<_>>();
        for (ok, bad, what) in [
            (
                ask(a(question), vec![]),
                ask(a(question + 1), vec![]),
                "question",
            ),
            (
                ask("Q?".into(), vec![a(choice)]),
                ask("Q?".into(), vec![a(choice + 1)]),
                "choice",
            ),
            (
                ask("Q?".into(), distinct(choices)),
                ask("Q?".into(), distinct(choices + 1)),
                "choices",
            ),
            (
                Request::ReportStatus {
                    parts: None,
                    run_id: run.id.clone(),
                    message: a(status),
                    completed: false,
                    completion_outcome: None,
                    ticket_gate: None,
                },
                Request::ReportStatus {
                    parts: None,
                    run_id: run.id.clone(),
                    message: a(status + 1),
                    completed: false,
                    completion_outcome: None,
                    ticket_gate: None,
                },
                "status",
            ),
        ] {
            assert!(mcp.agent(&token, ok).await.is_ok(), "{what}: at limit");
            assert!(mcp.agent(&token, bad).await.is_err(), "{what}: over limit");
        }
        for blank in ["", " ", " \t\n"] {
            assert!(mcp.agent(&token, ask(blank.into(), vec![])).await.is_err());
            assert!(mcp
                .agent(&token, ask("Q?".into(), vec![blank.into()]))
                .await
                .is_err());
        }
    }

    #[tokio::test]
    async fn capabilities_scope_questions_and_owner_actions_and_outbox_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = runs(dir.path());
        let mcp = RemoteMcp::open(
            dir.path(),
            &dir.path().join("spoke.sock"),
            HerdrClient::new("missing-herdr", "demo"),
        )
        .unwrap();
        mcp.prepare(a.clone()).unwrap();
        mcp.prepare(b.clone()).unwrap();
        let ta = mcp.store.lock().unwrap().data.channels[&a.id].token.clone();
        let tb = mcp.store.lock().unwrap().data.channels[&b.id].token.clone();
        let q = mcp
            .agent(
                &ta,
                Request::AskQuestion {
                    run_id: a.id.clone(),
                    text: "Which?".into(),
                    choices: vec!["yes".into()],
                },
            )
            .await
            .unwrap();
        let id = q["question"]["id"].as_str().unwrap().to_string();
        assert!(mcp
            .agent(
                &ta,
                Request::ReportStatus {
                    parts: None,
                    completion_outcome: None,
                    ticket_gate: None,
                    completed: false,
                    run_id: b.id.clone(),
                    message: "wrong run".into()
                }
            )
            .await
            .is_err());
        assert!(mcp
            .agent(
                &tb,
                Request::WaitAnswer {
                    run_id: b.id.clone(),
                    question_id: id.clone(),
                    wait_ms: 0
                }
            )
            .await
            .is_err());
        assert!(mcp
            .agent(
                &ta,
                Request::CreateProject {
                    slug: None,
                    setup: Default::default(),
                    name: "not authorized".into()
                }
            )
            .await
            .is_err());
        let event_id = mcp.sync(&[], &[], 0).unwrap().events[0].id.clone();
        drop(mcp);
        let mcp = RemoteMcp::open(
            dir.path(),
            &dir.path().join("spoke.sock"),
            HerdrClient::new("missing-herdr", "demo"),
        )
        .unwrap();
        assert_eq!(mcp.sync(&[], &[], 0).unwrap().events[0].id, event_id);
        let rejected = mcp
            .sync(
                &[],
                &[RemoteAnswer {
                    batch_id: None,
                    note: None,
                    shared_note: None,
                    run_id: b.id,
                    question_id: id.clone(),
                    answer: "yes".into(),
                }],
                0,
            )
            .unwrap();
        assert_eq!(rejected.answer_receipts, vec![id.clone()]);
        let unanswered = mcp
            .agent(
                &ta,
                Request::WaitAnswer {
                    run_id: a.id.clone(),
                    question_id: id.clone(),
                    wait_ms: 0,
                },
            )
            .await
            .unwrap();
        assert!(
            unanswered["question"]["answer"].is_null(),
            "wrong-run answer must never be applied"
        );
        mcp.sync(
            std::slice::from_ref(&event_id),
            &[RemoteAnswer {
                batch_id: None,
                note: None,
                shared_note: None,
                run_id: a.id.clone(),
                question_id: id.clone(),
                answer: "yes".into(),
            }],
            0,
        )
        .unwrap();
        let answer = mcp
            .agent(
                &ta,
                Request::WaitAnswer {
                    run_id: a.id.clone(),
                    question_id: id.clone(),
                    wait_ms: 0,
                },
            )
            .await
            .unwrap();
        assert_eq!(answer["question"]["answer"], "yes");
        mcp.agent(
            &ta,
            Request::AckDelivery {
                run_id: a.id.clone(),
                question_id: id.clone(),
            },
        )
        .await
        .unwrap();
        mcp.agent(
            &ta,
            Request::AckDelivery {
                run_id: a.id,
                question_id: id,
            },
        )
        .await
        .unwrap();
        assert_eq!(mcp.sync(&[], &[], 0).unwrap().events.len(), 1);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(dir.path().join("agent-state.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    #[tokio::test]
    async fn failed_durable_report_is_not_acknowledged_or_left_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let (run, _) = runs(dir.path());
        let mcp = RemoteMcp::open(
            dir.path(),
            &dir.path().join("spoke.sock"),
            HerdrClient::new("missing-herdr", "demo"),
        )
        .unwrap();
        mcp.prepare(run.clone()).unwrap();
        let token = mcp.store.lock().unwrap().data.channels[&run.id]
            .token
            .clone();
        let path = mcp.store.lock().unwrap().path.clone();
        mcp.store.lock().unwrap().path = dir.path().join("missing-parent/state.json");
        assert!(mcp
            .agent(
                &token,
                Request::ReportStatus {
                    parts: None,
                    completion_outcome: None,
                    ticket_gate: None,
                    completed: false,
                    run_id: run.id.clone(),
                    message: "not saved".into()
                }
            )
            .await
            .is_err());
        assert!(mcp.store.lock().unwrap().data.outbox.is_empty());
        mcp.store.lock().unwrap().path = path;
        mcp.agent(
            &token,
            Request::ReportStatus {
                parts: None,
                completion_outcome: None,
                ticket_gate: None,
                completed: false,
                run_id: run.id,
                message: "saved".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(mcp.sync(&[], &[], 0).unwrap().events.len(), 1);
    }
    #[test]
    fn legacy_execution_channels_migrate_recorded_targets_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let (mut run, _) = runs(dir.path());
        run.spoke_id = Some("recorded-spoke".into());
        run.host = "remote".into();
        let path = dir.path().join("legacy.json");
        let mut data = Data::default();
        run.herdr_target = None;
        data.channels.insert(
            run.id.clone(),
            Channel {
                run: run.clone(),
                token: "private".into(),
            },
        );
        std::fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
        let mut migrated = Durable::open(path.clone()).unwrap();
        assert_eq!(
            migrated.data.channels[&run.id].run.herdr_target,
            Some(crate::herdr::HerdrTarget::tui(&run.herdr_session))
        );
        migrated
            .edit(|data| {
                data.channels.get_mut(&run.id).unwrap().run.herdr_target = None;
                Ok(())
            })
            .unwrap();
        assert!(Durable::open(path).unwrap().data.channels[&run.id]
            .run
            .herdr_target
            .is_none());
    }
}

#[cfg(test)]
mod durability_tests {
    use super::*;
    #[test]
    fn private_json_returns_real_directory_sync_errors_and_tolerates_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.json");
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            assert!(private_json(&path, &1).is_err());
        }
        let _fault = crate::DirectorySyncFault::inject(libc::EOPNOTSUPP);
        private_json(&path, &1).unwrap();
    }

    #[test]
    fn private_json_lands_the_file_before_reporting_a_directory_sync_error() {
        // Pinned as it is today: Err is returned although the rename landed.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.json");
        let _fault = crate::DirectorySyncFault::inject(libc::EIO);
        let error = private_json(&path, &1).unwrap_err();
        assert!(
            format!("{error:#}").contains("Input/output error"),
            "{error:#}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1");
    }

    #[test]
    fn private_json_makes_a_leftover_world_readable_temp_file_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.json");
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, "old").unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
        private_json(&path, &1).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
    }

    #[test]
    fn a_failed_private_json_rename_leaves_the_fixed_temp_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote.json");
        std::fs::create_dir(&path).unwrap();
        assert!(private_json(&path, &1).is_err());
        assert!(path.with_extension("json.tmp").is_file());
    }

    #[test]
    fn an_edit_keeps_a_landed_change_and_warns_when_only_the_directory_sync_failed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-state.json");
        let mut durable = Durable::open(path.clone()).unwrap();
        let before = durable.data.next_sequence;
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            let value = durable
                .edit(|data| {
                    data.next_sequence += 10;
                    Ok("caller sees success")
                })
                .unwrap();
            assert_eq!(value, "caller sees success");
        }
        assert_eq!(durable.data.next_sequence, before + 10, "memory kept");
        assert_eq!(
            Durable::open(path.clone()).unwrap().data.next_sequence,
            before + 10,
            "disk holds the same change"
        );
        let warning = durable.durability_warning.clone().unwrap();
        assert!(warning.contains("Durability not confirmed"), "{warning}");
        // The next fully confirmed save clears the warning.
        durable
            .edit(|data| {
                data.next_sequence += 1;
                Ok(())
            })
            .unwrap();
        assert!(durable.durability_warning.is_none());
        assert_eq!(Durable::open(path).unwrap().data.next_sequence, before + 11);
    }

    #[test]
    fn an_edit_that_fails_before_the_rename_still_rolls_memory_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-state.json");
        let mut durable = Durable::open(path.clone()).unwrap();
        let before = durable.data.next_sequence;
        // A directory in the way makes the rename fail.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(durable
            .edit(|data| {
                data.next_sequence += 10;
                Ok(())
            })
            .is_err());
        assert_eq!(durable.data.next_sequence, before, "memory restored");
        assert!(durable.durability_warning.is_none());
    }

    fn conflict(question: &str) -> AnswerConflict {
        AnswerConflict {
            run_id: "run".into(),
            question_id: question.into(),
            answered_ms: 1,
            conflict_ms: 2,
        }
    }

    fn full_conflict_file(dir: &Path) -> PathBuf {
        let path = dir.join(ANSWER_CONFLICTS_FILE);
        let lines: String = (0..MAX_ANSWER_CONFLICTS)
            .map(|i| {
                format!(
                    "{}\n",
                    serde_json::to_string(&conflict(&format!("q{i}"))).unwrap()
                )
            })
            .collect();
        std::fs::write(&path, lines).unwrap();
        path
    }

    #[test]
    fn the_answer_conflict_rewrite_lands_and_never_panics_on_a_sync_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = full_conflict_file(dir.path());
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            record_answer_conflict(dir.path(), conflict("newest"));
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"newest\""), "the rewrite landed");
        assert!(!text.contains("\"q0\""), "the oldest record was dropped");
        assert_eq!(text.lines().count(), MAX_ANSWER_CONFLICTS);
    }

    #[test]
    fn a_leftover_wide_temp_file_is_made_private_in_the_answer_conflict_rewrite() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = full_conflict_file(dir.path());
        let tmp = path.with_extension("jsonl.tmp");
        std::fs::write(&tmp, "old").unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
        record_answer_conflict(dir.path(), conflict("newest"));
        // The temp was renamed over the file, so the file carries its mode.
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        assert!(std::fs::read_to_string(&path).unwrap().contains("newest"));
    }

    #[test]
    fn the_answer_conflict_append_makes_a_wider_existing_file_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ANSWER_CONFLICTS_FILE);
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        record_answer_conflict(dir.path(), conflict("first"));
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        assert!(std::fs::read_to_string(&path).unwrap().contains("first"));
    }

    struct Unserializable;
    impl Serialize for Unserializable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> std::result::Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("cannot serialize"))
        }
    }

    #[test]
    fn a_value_that_cannot_be_serialized_fails_before_any_temp_file_exists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(&path, "old").unwrap();
        let error = private_replace(&path, &Unserializable).err().unwrap();
        assert!(format!("{error:#}").contains("cannot serialize"));
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["state.json"], "no temp file was created or left");
    }
}
