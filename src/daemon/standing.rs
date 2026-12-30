//! Which run an MCP bridge may act for. The standing bridge (ADR 0012) gets
//! the live local Claude Code run of the pane whose foreground process started
//! it; any bridge follows its run's replacements (ADR 0006).

use super::*;
use crate::mcp::{ReconnectRequired, StandingHello};

#[cfg(test)]
mod tests;

/// What a bridge's call is about.
enum Subject<'a> {
    /// Something new, for the run that holds the conversation now.
    New,
    Question(&'a str),
    Batch(&'a str),
    Wait(&'a str),
}

impl Hub {
    /// Point an agent's call at the run the hub recorded as replacing the one
    /// it names: a launched bridge keeps that run ID across `/clear`. A call
    /// about something already asked or registered stays with the run that owns
    /// it. Returns the run now named, or `None` for any other request.
    pub(super) async fn follow_replacement(&self, request: &mut Request) -> Option<String> {
        let (run_id, subject) = match request {
            Request::ReportStatus { run_id, .. }
            | Request::ReportArtifact { run_id, .. }
            | Request::ReportPush { run_id, .. }
            | Request::AskQuestion { run_id, .. }
            | Request::AskQuestionBatch { run_id, .. }
            | Request::Work { run_id, .. }
            | Request::SendMessage { run_id, .. }
            | Request::Wait { run_id, .. } => (run_id, Subject::New),
            Request::WaitAnswer {
                run_id,
                question_id,
                ..
            }
            | Request::AckDelivery {
                run_id,
                question_id,
            } => (run_id, Subject::Question(question_id)),
            Request::GetQuestionBatch { run_id, batch_id } => (run_id, Subject::Batch(batch_id)),
            Request::CancelWait { run_id, wait_id } => (run_id, Subject::Wait(wait_id)),
            _ => return None,
        };
        if matches!(subject, Subject::New) {
            self.adopt_unseen_clear(run_id).await;
        }
        let store = self.store.lock().unwrap();
        let data = &store.data;
        let mut chain = data.replacement_chain(run_id);
        let owner = match subject {
            Subject::New => None,
            Subject::Question(id) => store.question(id).map(|q| &q.run_id),
            Subject::Batch(id) => data
                .question_batches
                .iter()
                .find(|b| b.id == id)
                .map(|b| &b.run_id),
            Subject::Wait(id) => data.waits.iter().find(|w| w.id == id).map(|w| &w.run_id),
        };
        // With no owner, the latest run: for anything new, and so that an unknown
        // ID is refused in the name of the run now asking.
        let acting = match owner {
            Some(owner) => chain.find(|run| &run.id == owner),
            None => chain.last(),
        };
        if let Some(run) = acting {
            run_id.clone_from(&run.id);
        }
        Some(run_id.clone())
    }

    /// Adopt a `/clear` the poll has not seen yet, so a new call does not land
    /// on a run that is about to be replaced.
    async fn adopt_unseen_clear(&self, run_id: &str) {
        let latest = self
            .store
            .lock()
            .unwrap()
            .data
            .replacement_chain(run_id)
            .last()
            .cloned();
        let Some(run) = latest.filter(|run| {
            run.host == LOCAL_HOST
                && run.cli == "claude"
                && run.status == RunStatus::Running
                && run.exited_ms.is_none()
                && run.archived_ms.is_none()
        }) else {
            return;
        };
        // An older snapshot recorded after this adoption would replace the new
        // run with one for the cleared conversation.
        let _reading = self.host_reading.lock().await;
        let panes = self.host_panes(LOCAL_HOST).await;
        if let Err(error) = self.record_observation(&run, &panes, runs::Observation::Poll) {
            eprintln!("could not observe {} before its report: {error:#}", run.id);
        }
    }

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
        let _reading = self.host_reading.lock().await;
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
