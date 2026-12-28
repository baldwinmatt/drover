//! A run's `drover_wait` call (ADR 0013).

use super::*;
use crate::waits::{WaitKind, WaitReceipt};

impl Hub {
    /// Register a wait for a run that can be woken: the same gate as an owner
    /// prompt. The prompt timer fires and delivers it.
    pub(super) async fn register_wait(
        &self,
        run_id: &str,
        kind: WaitKind,
        target_run: Option<&str>,
        deadline_seconds: Option<u64>,
        request_key: Option<&str>,
    ) -> Result<WaitReceipt> {
        let run = self.recorded_run(run_id)?;
        let panes = self.host_panes(&run.host).await;
        let gate = self.prompt_gate(&run, &panes);
        anyhow::ensure!(
            gate.enabled,
            "Drover could not wake this run: {}",
            gate.reason
        );
        self.store.lock().unwrap().register_wait(
            run_id,
            kind,
            target_run,
            deadline_seconds,
            request_key,
        )
    }
}

#[cfg(test)]
mod tests;
