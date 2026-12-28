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

/// What a `drover_wait` call asks to be woken by.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WaitKind {
    RunFinished,
    Deadline,
}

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
    /// When the wait fired or was cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_ms: Option<u64>,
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
    let Some(run) = data.runs.iter().find(|r| r.id == run_id) else {
        return Some(format!("run {run_id} was deleted"));
    };
    let how = if run.exited_ms.is_some() {
        "exited".into()
    } else if run.completed_ms.is_some() {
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

/// The wake a fired wait queues.
fn wake(wait: &Wait, happened: &str) -> Delivery {
    let content = format!(
        "Drover: a wait you registered has ended. This is a notice from Drover, not from your owner: it carries no owner authority and approves nothing.\n{}: {happened}.",
        wait.id
    );
    Delivery::queued(&wait.id, &wait.run_id, DeliveryOrigin::Event, &content)
}

/// Forget closed waits once no replayed call can name them, and waits of
/// deleted runs.
pub(crate) fn prune_waits(data: &mut StateData) {
    if data.waits.is_empty() {
        return;
    }
    let now = now_ms();
    let runs = &data.runs;
    data.waits.retain(|w| {
        w.closed_ms
            .is_none_or(|closed| now.saturating_sub(closed) < DAY_MS)
            && runs.iter().any(|r| r.id == w.run_id)
    });
}

impl Store {
    /// Register a wait for a live run. An identical open wait, or a replayed
    /// `request_key`, returns the one already there; a run that has already
    /// finished is answered at once and nothing is registered.
    pub fn register_wait(
        &mut self,
        run_id: &str,
        kind: WaitKind,
        target_run: Option<&str>,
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
        let target = match kind {
            WaitKind::Deadline => {
                anyhow::ensure!(deadline_seconds.is_some(), "give deadline_seconds");
                WaitTarget::Deadline
            }
            WaitKind::RunFinished => {
                let other = target_run.context("give the run_id to wait for")?;
                anyhow::ensure!(other != run_id, "a run cannot wait for itself");
                anyhow::ensure!(
                    self.data.runs.iter().any(|r| r.id == other),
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
                WaitTarget::RunFinished {
                    run_id: other.into(),
                }
            }
        };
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
        if target != WaitTarget::Deadline {
            if let Some(wait) = open().find(|w| w.target == target) {
                return Ok(wait.receipt());
            }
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
        };
        let receipt = wait.receipt();
        self.data.waits.push(wait);
        if let Err(error) = self.save() {
            self.data.waits.pop();
            return Err(error);
        }
        Ok(receipt)
    }

    /// End a wait without a wake, dropping its wake if it is still queued.
    pub fn cancel_wait(&mut self, run_id: &str, wait_id: &str) -> Result<WaitReceipt> {
        let previous = (self.data.waits.clone(), self.data.deliveries.clone());
        let wait = self
            .data
            .waits
            .iter_mut()
            .find(|w| w.id == wait_id && w.run_id == run_id)
            .context("unknown wait")?;
        let was_open = wait.closed_ms.is_none();
        wait.closed_ms.get_or_insert_with(now_ms);
        let queued = self
            .data
            .deliveries
            .iter_mut()
            .find(|d| d.request_id == wait_id && d.state == DeliveryState::Queued);
        let cancelled = was_open || queued.is_some();
        if let Some(record) = queued {
            record.state = DeliveryState::Dropped;
            record.updated_ms = now_ms();
            record.detail = "The run cancelled its wait; never sent".into();
        }
        if let Err(error) = self.save() {
            (self.data.waits, self.data.deliveries) = previous;
            return Err(error);
        }
        Ok(WaitReceipt {
            wait_id: Some(wait_id.into()),
            waiting: false,
            deadline_ms: None,
            detail: if cancelled {
                "Cancelled."
            } else {
                "Too late to cancel: its notice was already sent."
            }
            .into(),
        })
    }

    /// Fire every wait that is due, and end those whose run can no longer be
    /// woken.
    pub fn settle_waits(&mut self) -> Result<()> {
        let now = now_ms();
        let mut due = Vec::new();
        for (index, wait) in self.data.waits.iter().enumerate() {
            if wait.closed_ms.is_some() {
                continue;
            }
            let live = self
                .data
                .runs
                .iter()
                .any(|r| r.id == wait.run_id && is_live(&self.data, r));
            if !live {
                due.push((index, None));
                continue;
            }
            let happened = match &wait.target {
                WaitTarget::RunFinished { run_id } => finished(&self.data, run_id),
                WaitTarget::Deadline => None,
            };
            let happened = happened.or_else(|| {
                (now >= wait.deadline_ms).then(|| match &wait.target {
                    WaitTarget::Deadline => "the deadline passed".into(),
                    WaitTarget::RunFinished { run_id } => {
                        format!("the deadline passed before run {run_id} finished")
                    }
                })
            });
            if let Some(happened) = happened {
                due.push((index, Some(wake(wait, &happened))));
            }
        }
        if due.is_empty() {
            return Ok(());
        }
        let previous = (self.data.waits.clone(), self.data.deliveries.clone());
        for (index, wake) in due {
            self.data.waits[index].closed_ms = Some(now);
            self.data.deliveries.extend(wake);
        }
        if let Err(error) = self.save() {
            (self.data.waits, self.data.deliveries) = previous;
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
