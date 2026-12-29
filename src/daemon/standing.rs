//! Which run the standing MCP bridge (ADR 0012) may act for: the live local
//! Claude Code run of the pane whose foreground process started it.

use super::*;
use crate::mcp::{ReconnectRequired, StandingHello};

#[cfg(test)]
mod tests;

impl Hub {
    pub(super) async fn resolve_standing_client(
        &self,
        hello: StandingHello,
        peer_pid: u32,
    ) -> Result<Option<String>> {
        let StandingHello {
            bridge,
            native,
            pane_id,
        } = hello;
        anyhow::ensure!(
            bridge.pid == peer_pid
                && bridge.parent == native.pid
                && native.native_kind() == Some("claude"),
            "Unverified native MCP peer"
        );
        native.ensure_current()?;
        if let Err(refused) = bridge.ensure_current() {
            // Refused before anything is reconciled. A bridge that outlived its
            // binary's replacement lands here, so the foreground process of a
            // pane with a run is told what to do about it.
            anyhow::ensure!(
                !self.leads_tracked_pane(&pane_id, native.pid, native.group),
                ReconnectRequired
            );
            return Err(refused);
        }
        self.run_for_pane_process(&pane_id, native.pid, native.group)
            .await
    }

    /// Whether the process could hold a run: it leads its group and the pane
    /// has a Claude Code run. Costs no Herdr call.
    fn leads_tracked_pane(&self, pane_id: &str, pid: u32, group: u32) -> bool {
        pid == group && !self.claude_runs(pane_id).is_empty()
    }

    /// A CLI that merely inherited the pane's environment (one started by the
    /// pane's agent, or in a multiplexer inside the pane) does not lead the
    /// pane's foreground process group and gets no run.
    async fn run_for_pane_process(
        &self,
        pane_id: &str,
        pid: u32,
        group: u32,
    ) -> Result<Option<String>> {
        // Every Claude Code session asks; only a tracked pane costs Herdr calls.
        if !self.leads_tracked_pane(pane_id, pid, group) {
            return Ok(None);
        }
        let foreground = self
            .herdr
            .foreground_group(pane_id)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        if foreground != Some(group) {
            return Ok(None);
        }
        let panes = self.host_panes(LOCAL_HOST).await;
        // A `/clear`, a resume or a Herdr restart the poll has not seen yet is
        // reconciled first, so the call never lands on a replaced run.
        for run in self.claude_runs(pane_id) {
            self.record_observation(&run, &panes, runs::Observation::Poll)?;
        }
        let panes = panes.map_err(|e| anyhow::anyhow!(e.message))?;
        Ok(self
            .claude_runs(pane_id)
            .into_iter()
            .filter(|run| run.exited_ms.is_none())
            .find(|run| {
                self.endpoint_for_run(run).is_ok_and(|endpoint| {
                    matching_instance(run, &panes, &endpoint.session()).is_ok()
                })
            })
            .map(|run| run.id))
    }

    /// The pane's unarchived local Claude Code runs, exited ones included.
    fn claude_runs(&self, pane_id: &str) -> Vec<Run> {
        self.store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .filter(|run| {
                run.host == LOCAL_HOST
                    && run.cli == "claude"
                    && run.pane_id.as_deref() == Some(pane_id)
                    && run.herdr_session == self.herdr.session
                    && run.archived_ms.is_none()
                    && run.replaced_by.is_none()
            })
            .cloned()
            .collect()
    }
}
