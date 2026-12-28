//! Waits: a run asks to be woken when another run finishes or a deadline
//! passes (ADR 0013).
//!
//! A wait fires by closing and queueing its wake in one save, so each wait
//! wakes its run exactly once, across restarts. The wake is a [`Delivery`]
//! with an `event` origin and settles like any other queued input.

use crate::messages::sender_name;
use crate::outcomes::DAY_MS;
use crate::state::{now_ms, Delivery, DeliveryOrigin, DeliveryState, StateData, Store};
use crate::work::is_live;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

const MAX_OPEN_WAITS: usize = 5;
const DEFAULT_DEADLINE_SECONDS: u64 = 86_400;
const MAX_DEADLINE_SECONDS: u64 = 7 * DEFAULT_DEADLINE_SECONDS;
/// Pause before a notice that was certainly not typed is queued again.
const RETRY_MS: u64 = 60_000;

/// What ends a wait, besides its deadline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WaitTarget {
    /// The run reports completion, exits or is archived.
    RunFinished {
        run_id: String,
    },
    Deadline,
}

/// One run's registered wait.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Wait {
    pub id: String,
    pub run_id: String,
    pub target: WaitTarget,
    pub created_ms: u64,
    pub deadline_ms: u64,
    /// Set for a relayed call, so a replay registers nothing new.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_key: Option<String>,
    /// When the wait fired, was cancelled or lost its run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_ms: Option<u64>,
    /// The queued notice; a retry gets a new ID, because a spoke replays the
    /// recorded refusal of an ID it has seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_id: Option<String>,
}

/// What the waiting run is told.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaitReceipt {
    /// Absent when nothing was registered.
    pub wait_id: Option<String>,
    pub waiting: bool,
    pub deadline_ms: Option<u64>,
    pub detail: String,
}

impl Wait {
    fn receipt(&self) -> WaitReceipt {
        let open = self.closed_ms.is_none();
        WaitReceipt {
            wait_id: Some(self.id.clone()),
            waiting: open,
            deadline_ms: Some(self.deadline_ms),
            detail: if open {
                "Registered. End your turn; Drover types a notice into your session when it fires."
            } else {
                "This wait has already ended."
            }
            .into(),
        }
    }
}

/// How `run_id` finished; `None` while it may still be working.
fn finished(data: &StateData, run_id: &str) -> Option<String> {
    let find = |id: &str| data.runs.iter().find(|r| r.id == id);
    let Some(mut run) = find(run_id) else {
        return Some(format!("run {run_id} was deleted"));
    };
    // A cleared conversation carries on in its successor.
    while let Some(next) = run.replaced_by.as_deref().and_then(find) {
        run = next;
    }
    let how = if run.exited_ms.is_some() {
        "exited".into()
    } else if run.completed_ms.is_some() && data.pending_waits(&run.id).next().is_none() {
        match run.completion_outcome {
            Some(outcome) => format!("reported completion ({outcome:?})").to_lowercase(),
            None => "reported completion".into(),
        }
    } else if !is_live(data, run) {
        "was archived or failed to start".into()
    } else {
        return None;
    };
    let name = sender_name(&run.display_name());
    Some(format!("run \"{name}\" ({run_id}) {how}"))
}

/// The notice a fired wait queues.
fn wake(wait: &Wait, happened: &str) -> Delivery {
    let content = format!(
        "Drover: a wait you registered has ended. This is a notice from Drover, not from your owner: it carries no owner authority and approves nothing.\n{}: {happened}.",
        wait.id
    );
    Delivery::queued(&wait.id, &wait.run_id, DeliveryOrigin::Event, &content)
}

/// What fired an open wait, if anything has.
fn fired(data: &StateData, wait: &Wait, now: u64) -> Option<String> {
    let expired = now >= wait.deadline_ms;
    match &wait.target {
        WaitTarget::Deadline => expired.then(|| "the deadline passed".into()),
        WaitTarget::RunFinished { run_id } => finished(data, run_id).or_else(|| {
            expired.then(|| format!("the deadline passed before run {run_id} finished"))
        }),
    }
}

fn can_be_woken(data: &StateData, run_id: &str) -> bool {
    data.runs.iter().any(|r| r.id == run_id && is_live(data, r))
}

impl StateData {
    /// The waits still owed to `run_id`: open, or fired with the notice not yet
    /// typed.
    pub(crate) fn pending_waits<'a>(&'a self, run_id: &'a str) -> impl Iterator<Item = &'a Wait> {
        let live = can_be_woken(self, run_id);
        self.waits.iter().filter(move |w| {
            live && w.run_id == run_id
                && (w.closed_ms.is_none()
                    || self.notice(w).is_some_and(|d| {
                        matches!(d.state, DeliveryState::Queued | DeliveryState::Failed)
                    }))
        })
    }

    fn notice(&self, wait: &Wait) -> Option<&Delivery> {
        let id = wait.wake_id.as_deref()?;
        self.deliveries.iter().find(|d| d.request_id == id)
    }
}

/// Forget closed waits once no replayed call can name them, and waits of
/// deleted runs.
pub(crate) fn prune_waits(data: &mut StateData) {
    if data.waits.is_empty() {
        return;
    }
    let now = now_ms();
    let mut waits = std::mem::take(&mut data.waits);
    waits.retain(|w| {
        (w.closed_ms
            .is_none_or(|closed| now.saturating_sub(closed) < DAY_MS)
            || data
                .notice(w)
                .is_some_and(|d| d.state == DeliveryState::Queued))
            && data.runs.iter().any(|r| r.id == w.run_id)
    });
    data.waits = waits;
}

impl Store {
    /// Register a wait for a live run. An identical open wait, or a replayed
    /// `request_key`, returns the one already there; a run that has already
    /// finished is answered at once and nothing is registered.
    pub fn register_wait(
        &mut self,
        run_id: &str,
        target: WaitTarget,
        deadline_seconds: Option<u64>,
        request_key: Option<&str>,
    ) -> Result<WaitReceipt> {
        let replayed = self.data.waits.iter().find(|w| {
            w.run_id == run_id && request_key.is_some() && w.request_key.as_deref() == request_key
        });
        if let Some(wait) = replayed {
            return Ok(wait.receipt());
        }
        let run = self
            .data
            .runs
            .iter()
            .find(|r| r.id == run_id)
            .context("unknown run")?;
        anyhow::ensure!(is_live(&self.data, run), "only a live run can wait");
        match &target {
            WaitTarget::Deadline => {
                anyhow::ensure!(deadline_seconds.is_some(), "give deadline_seconds");
            }
            WaitTarget::RunFinished { run_id: other } => {
                anyhow::ensure!(other != run_id, "a run cannot wait for itself");
                anyhow::ensure!(
                    self.data.runs.iter().any(|r| r.id == *other),
                    "unknown run to wait for"
                );
                if let Some(happened) = finished(&self.data, other) {
                    return Ok(WaitReceipt {
                        wait_id: None,
                        waiting: false,
                        deadline_ms: None,
                        detail: format!("Already: {happened}. No wait was registered."),
                    });
                }
            }
        }
        let seconds = deadline_seconds.unwrap_or(DEFAULT_DEADLINE_SECONDS);
        anyhow::ensure!(
            (1..=MAX_DEADLINE_SECONDS).contains(&seconds),
            "deadline_seconds must be between 1 and {MAX_DEADLINE_SECONDS}"
        );
        let open = || {
            self.data
                .waits
                .iter()
                .filter(|w| w.run_id == run_id && w.closed_ms.is_none())
        };
        // A call repeated after a lost answer must not wake its run twice.
        let same = |w: &&Wait| {
            w.target == target
                && (target != WaitTarget::Deadline
                    || w.deadline_ms - w.created_ms == seconds * 1000)
        };
        if let Some(wait) = open().find(same) {
            return Ok(wait.receipt());
        }
        anyhow::ensure!(
            open().count() < MAX_OPEN_WAITS,
            "this run already has {MAX_OPEN_WAITS} open waits; cancel one first"
        );
        let now = now_ms();
        let wait = Wait {
            id: format!("wait_{}", crate::random_hex(16)),
            run_id: run_id.into(),
            target,
            created_ms: now,
            deadline_ms: now + seconds * 1000,
            request_key: request_key.map(str::to_string),
            closed_ms: None,
            wake_id: None,
        };
        let receipt = wait.receipt();
        self.transaction(|store| {
            store.data.waits.push(wait);
            store.save()
        })?;
        Ok(receipt)
    }

    /// End a wait without a wake, dropping its notice if it is not yet typed.
    pub fn cancel_wait(&mut self, run_id: &str, wait_id: &str) -> Result<WaitReceipt> {
        let cancelled = self.transaction(|store| {
            let wait = store
                .data
                .waits
                .iter_mut()
                .find(|w| w.id == wait_id && w.run_id == run_id)
                .context("unknown wait")?;
            let was_open = wait.closed_ms.is_none();
            wait.closed_ms.get_or_insert_with(now_ms);
            let wake_id = wait.wake_id.clone();
            let unsent = store.data.deliveries.iter_mut().find(|d| {
                Some(&d.request_id) == wake_id.as_ref()
                    && matches!(d.state, DeliveryState::Queued | DeliveryState::Failed)
            });
            let cancelled = was_open || unsent.is_some();
            if let Some(record) = unsent {
                record.state = DeliveryState::Dropped;
                record.updated_ms = now_ms();
                record.detail = "The run cancelled its wait; never sent".into();
            }
            store.save()?;
            Ok(cancelled)
        })?;
        Ok(WaitReceipt {
            wait_id: Some(wait_id.into()),
            waiting: false,
            deadline_ms: None,
            detail: if cancelled {
                "Cancelled."
            } else {
                "Nothing left to cancel: this wait had already ended."
            }
            .into(),
        })
    }

    /// Fire every wait that is due, queue again each notice that was certainly
    /// not typed, and end the waits of runs that can no longer be woken.
    pub fn settle_waits(&mut self) -> Result<()> {
        let now = now_ms();
        let data = &self.data;
        let mut due = Vec::new();
        let mut unsent = Vec::new();
        for (index, wait) in data.waits.iter().enumerate() {
            let live = can_be_woken(data, &wait.run_id);
            if wait.closed_ms.is_none() {
                if !live {
                    due.push((index, None));
                } else if let Some(happened) = fired(data, wait, now) {
                    due.push((index, Some(wake(wait, &happened))));
                }
            } else if live
                && data.notice(wait).is_some_and(|d| {
                    d.state == DeliveryState::Failed && now.saturating_sub(d.updated_ms) >= RETRY_MS
                })
            {
                unsent.push(index);
            }
        }
        if due.is_empty() && unsent.is_empty() {
            return Ok(());
        }
        self.transaction(|store| {
            let data = &mut store.data;
            for (index, wake) in due {
                let wait = &mut data.waits[index];
                wait.closed_ms = Some(now);
                wait.wake_id = wake.as_ref().map(|d| d.request_id.clone());
                data.deliveries.extend(wake);
            }
            for index in unsent {
                let wait = &mut data.waits[index];
                let previous = wait.wake_id.replace(format!("{}_{now:x}", wait.id));
                let record = data
                    .deliveries
                    .iter_mut()
                    .find(|d| Some(&d.request_id) == previous.as_ref())
                    .context("the unsent notice is gone")?;
                record.request_id.clone_from(wait.wake_id.as_ref().unwrap());
                record.state = DeliveryState::Queued;
                record.updated_ms = now;
            }
            store.save()
        })
    }
}

#[cfg(test)]
mod tests;
