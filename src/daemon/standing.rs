//! Which run an MCP bridge may act for. The standing bridge (ADR 0012) gets
//! the live local Claude Code run of the pane whose foreground process started
//! it; any bridge follows its run's replacements (ADR 0006).

use super::*;
use crate::artifacts::{ArtifactGroup, ArtifactReference, ArtifactType};
use crate::mcp::{ReconnectRequired, StandingHello};
use crate::state::BatchQuestionInput;

#[cfg(test)]
mod tests;

/// What a bridge's call is about.
enum Subject<'a> {
    /// Something new, for the run that holds the conversation now.
    New,
    /// The four below are new too, unless a run of the chain already recorded
    /// exactly this: then the call is a retry, answered by that run.
    AskBatch {
        request_id: &'a str,
        questions: &'a [BatchQuestionInput],
    },
    Message {
        to_run: &'a str,
        request_id: &'a str,
        text: &'a str,
    },
    Push {
        report_id: &'a str,
        repository: &'a str,
        reference: &'a str,
        sha: Option<&'a str>,
    },
    Artifact {
        report_id: &'a str,
        reference: &'a ArtifactReference,
        group: Option<ArtifactGroup>,
        title: &'a str,
        handoff: bool,
        declared_type: Option<ArtifactType>,
    },
    Question(&'a str),
    Batch(&'a str),
    Wait(&'a str),
}

impl Subject<'_> {
    /// Whether the call starts something, so must not land on a run a `/clear`
    /// is about to replace.
    fn is_new(&self) -> bool {
        !matches!(self, Self::Question(_) | Self::Batch(_) | Self::Wait(_))
    }

    /// Whether `run_id` already holds what this call is about.
    fn made_by(&self, store: &Store, run_id: &str) -> bool {
        let data = &store.data;
        match *self {
            Self::New => false,
            Self::AskBatch {
                request_id,
                questions,
            } => data
                .question_batches
                .iter()
                .any(|b| b.run_id == run_id && b.request_id == request_id && b.input == questions),
            Self::Message {
                to_run,
                request_id,
                text,
            } => matches!(
                store.message_receipt(run_id, request_id, to_run, text),
                Ok(Some(_))
            ),
            Self::Push {
                report_id,
                repository,
                reference,
                sha,
            } => store.push_reported(run_id, report_id, repository, reference, sha),
            Self::Artifact {
                report_id,
                reference,
                group,
                title,
                handoff,
                declared_type,
            } => data.artifact_data.reports.iter().any(|r| {
                r.run_id == run_id
                    && r.id == report_id.trim()
                    && r.repeats(reference, group, title, handoff, declared_type)
            }),
            Self::Question(id) => store.question(id).is_some_and(|q| q.run_id == run_id),
            Self::Batch(id) => data
                .question_batches
                .iter()
                .any(|b| b.id == id && b.run_id == run_id),
            Self::Wait(id) => data.waits.iter().any(|w| w.id == id && w.run_id == run_id),
        }
    }
}

impl Hub {
    /// Point an agent's call at the run the hub recorded as replacing the one
    /// it names: a launched bridge keeps that run ID across `/clear`. A call
    /// about something already asked, sent, reported or registered, an exact
    /// retry included, stays with the run that owns it. Returns the run now named, or `None` for any other request.
    pub(super) async fn follow_replacement(&self, request: &mut Request) -> Option<String> {
        let (run_id, subject) = match request {
            Request::ReportStatus { run_id, .. }
            | Request::AskQuestion { run_id, .. }
            | Request::Work { run_id, .. }
            | Request::Wait { run_id, .. } => (run_id, Subject::New),
            Request::AskQuestionBatch {
                run_id,
                request_id,
                questions,
            } => (
                run_id,
                Subject::AskBatch {
                    request_id,
                    questions,
                },
            ),
            Request::SendMessage {
                run_id,
                to_run,
                request_id,
                text,
            } => (
                run_id,
                Subject::Message {
                    to_run,
                    request_id,
                    text,
                },
            ),
            Request::ReportPush {
                run_id,
                report_id,
                repository,
                reference,
                sha,
            } => (
                run_id,
                Subject::Push {
                    report_id,
                    repository,
                    reference,
                    sha: sha.as_deref(),
                },
            ),
            Request::ReportArtifact {
                run_id,
                report_id,
                reference,
                group,
                title,
                handoff,
                declared_type,
                ..
            } => (
                run_id,
                Subject::Artifact {
                    report_id,
                    reference,
                    group: *group,
                    title,
                    handoff: *handoff,
                    declared_type: *declared_type,
                },
            ),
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
        if subject.is_new() {
            self.adopt_unseen_clear(run_id).await;
        }
        let store = self.store.lock().unwrap();
        let chain = || store.data.replacement_chain(run_id);
        // With no owner, the latest run: for anything new, and so that an unknown
        // ID is refused in the name of the run now asking.
        let acting = chain()
            .find(|run| subject.made_by(&store, &run.id))
            .or_else(|| chain().last());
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
        if let Err(error) = self.observe_local_host().await {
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
        // A `/clear`, a resume or a Herdr restart the poll has not seen yet is
        // reconciled first, so the call never lands on a replaced run.
        let panes = self
            .observe_local_host()
            .await?
            .map_err(|e| anyhow::anyhow!(e.message))?;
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
        let store = self.store.lock().unwrap();
        let data = &store.data;
        data.runs
            .iter()
            .filter(|run| {
                run.host == LOCAL_HOST
                    && run.cli == "claude"
                    && run.pane_id.as_deref() == Some(pane_id)
                    && run.herdr_session == self.herdr.session
                    && run.archived_ms.is_none()
                    && data.replacement_of(run).is_none()
            })
            .cloned()
            .collect()
    }
}
