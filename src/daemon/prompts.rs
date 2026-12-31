use super::*;
use crate::host::turn_mark_of;
use crate::state::TurnMark;

#[cfg(test)]
mod tests;

const PROMPT_UNKNOWN: &str = "The send did not report a result; the prompt may have reached the pane and will not be sent again";

/// Why a queued prompt waits on a CLI that may have lost its server.
const RECONNECTING_WAIT: &str =
    "Waiting for the agent to reconnect to its server, or for its screen to be readable";

/// A remote refusal that proves nothing was typed, as fixed text. Anything
/// else (a lost reply, a timeout, an ambiguous journal entry) is uncertain.
fn nothing_sent(kind: &str) -> Option<String> {
    let reason = match kind {
        "host_unreachable" => "the host was unreachable",
        "identity_mismatch" | "unknown_run" => "the run no longer matches its pane",
        "not_idle" => "the run was no longer idle",
        "snapshot_failed" => "the host's panes could not be read",
        "spoke_unsupported" => "the spoke does not support prompts",
        "not_installed" => "Herdr is not installed",
        "agent_pane_busy" => "the agent pane was busy",
        "line_limit" => "Herdr refused the prompt",
        _ => return None,
    };
    Some(format!("Nothing was sent: {reason}"))
}

#[derive(Debug, PartialEq, Eq)]
enum PaneObservation {
    Observed,
    Unobserved,
    IdentityLost,
}

/// Settles an owner prompt as unknown if its send is cancelled mid-flight.
struct PromptDelivery<'a> {
    store: &'a Mutex<Store>,
    run_id: &'a str,
    request_id: &'a str,
    armed: bool,
}
impl Drop for PromptDelivery<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.store
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .settle_delivery_forced(
                    self.run_id,
                    self.request_id,
                    DeliveryState::Unknown,
                    "The request was interrupted while sending; the prompt may have reached the pane and will not be sent again",
                );
        }
    }
}

impl Hub {
    /// The send control for one run, from the same evidence the dispatcher uses.
    pub(super) fn prompt_gate(
        &self,
        run: &Run,
        panes: &Result<Vec<Pane>, HerdrError>,
    ) -> crate::run_controls::Capability {
        let (outage, unresolved) = {
            let store = self.store.lock().unwrap();
            (
                run.host == LOCAL_HOST && store.data.host_outages.contains_key(&self.herdr.session),
                store.data.unresolved_prompt(&run.id),
            )
        };
        let session = self.run_session(run);
        crate::run_controls::prompt_capability(
            run,
            &crate::run_controls::PromptInputs {
                unresolved_prompt: unresolved,
                host_outage: outage,
                host_offline: self.host_offline(run),
                endpoint: self
                    .endpoint_for_run(run)
                    .map(|_| ())
                    .map_err(|e| format!("{e:#}")),
                panes: panes
                    .as_ref()
                    .map(Vec::as_slice)
                    .map_err(|e| e.message.clone()),
                session: &session,
            },
        )
    }

    /// The run and its host's panes, read again if the run was rebound meanwhile.
    async fn run_with_panes(&self, run_id: &str) -> Result<(Run, Result<Vec<Pane>, HerdrError>)> {
        let mut run = self.recorded_run(run_id)?;
        let mut panes = self.host_panes(&run.host).await;
        if let Some(reread) = self.reread_if_rebound(&mut run).await {
            panes = reread;
        }
        Ok((run, panes))
    }

    pub(super) async fn owner_prompts(&self, run_id: &str) -> Result<Response> {
        let (run, panes) = self.run_with_panes(run_id).await?;
        let (owner_prompts, sent) = {
            let store = self.store.lock().unwrap();
            (store.deliveries_for(run_id), store.deliveries_from(run_id))
        };
        let send = self.prompt_gate(&run, &panes);
        Ok(Response::OwnerPrompts {
            ok: true,
            owner_prompts,
            send,
            sent,
        })
    }

    /// Freeze the prompt and queue it, then try the head at once. A refusal
    /// leaves nothing behind, so the caller keeps its draft.
    pub(super) async fn queue_owner_prompt(
        &self,
        run_id: &str,
        request_id: &str,
        content: &str,
    ) -> Result<Response> {
        let existing = self.store.lock().unwrap().delivery(request_id);
        if existing.is_none() {
            let (run, panes) = self.run_with_panes(run_id).await?;
            let gate = self.prompt_gate(&run, &panes);
            anyhow::ensure!(gate.enabled, "{}", gate.reason);
        }
        self.store
            .lock()
            .unwrap()
            .enqueue_owner_prompt(run_id, request_id, content)?;
        if existing.is_none() {
            self.deliver_owner_prompt(run_id).await;
        }
        self.owner_prompts(run_id).await
    }

    /// Attempt each run's head once. Called on a timer and after every enqueue.
    pub(super) async fn deliver_owner_prompts(&self) {
        if let Err(error) = self.store.lock().unwrap().settle_waits() {
            eprintln!("could not save fired waits; they fire on a later tick: {error:#}");
        }
        let runs: Vec<String> = {
            let store = self.store.lock().unwrap();
            let mut ids: Vec<String> = Vec::new();
            for d in &store.data.deliveries {
                if matches!(d.state, DeliveryState::Queued | DeliveryState::Submitted)
                    && !ids.contains(&d.run_id)
                {
                    ids.push(d.run_id.clone());
                }
            }
            ids
        };
        for run_id in runs {
            self.deliver_owner_prompt(&run_id).await;
        }
    }

    /// Send the head prompt only to a verified idle instance of the recorded
    /// conversation, and never more than once.
    async fn deliver_owner_prompt(&self, run_id: &str) {
        let Ok(run) = self.recorded_run(run_id) else {
            return;
        };
        if run.archived_ms.is_some() || run.exited_ms.is_some() {
            self.store
                .lock()
                .unwrap()
                .settle_submitted_unknown(run_id, crate::state::now_ms());
            let reason = if run.archived_ms.is_some() {
                "The run was archived; nothing was sent"
            } else {
                "The agent exited; nothing was sent"
            };
            let _ = self
                .store
                .lock()
                .unwrap()
                .fail_queued_deliveries(run_id, reason);
            return;
        }
        // Whatever the pane shows, a submission is not left open indefinitely.
        self.store
            .lock()
            .unwrap()
            .cap_submitted(run_id, crate::state::now_ms());
        // Evidence is only as new as the snapshot, not the moment it is read.
        let snapshot_ms = crate::state::now_ms();
        let Ok(panes) = self.host_panes(&run.host).await else {
            self.hold_owner_prompt(run_id, &self.unobserved_reason(&run));
            return;
        };
        // The 60 s clock runs only on ticks that actually observed the pane.
        // A lost identity can never be proven again, so it settles at once.
        match self.observe_prompt_delivery(&run, &panes, snapshot_ms) {
            PaneObservation::Observed => {
                self.store
                    .lock()
                    .unwrap()
                    .expire_submitted(run_id, crate::state::now_ms());
            }
            PaneObservation::IdentityLost => {
                self.store
                    .lock()
                    .unwrap()
                    .settle_submitted_identity_lost(run_id, crate::state::now_ms());
            }
            PaneObservation::Unobserved => {}
        }
        let head = {
            let mut store = self.store.lock().unwrap();
            let now = crate::state::now_ms();
            let head = store.next_deliverable(run_id, now);
            if head.is_none() {
                // Say why the queued prompt waits; when it is delivered is unchanged.
                store.note_saved_answer_wait(run_id, now);
            }
            head
        };
        let Some(head) = head else {
            return;
        };
        if let Some(reason) = self.prompt_wait_reason(&run, &panes) {
            self.hold_owner_prompt(run_id, &reason);
            return;
        }
        // Re-observe under the same input gate as trust, wakes and controls so
        // no other send can stale the evidence between check and input.
        let _guard = self.interactions.lock().await;
        let Ok(run) = self.recorded_run(run_id) else {
            return;
        };
        let Ok(panes) = self.host_panes(&run.host).await else {
            self.hold_owner_prompt(run_id, &self.unobserved_reason(&run));
            return;
        };
        if let Some(reason) = self.prompt_wait_reason(&run, &panes) {
            self.hold_owner_prompt(run_id, &reason);
            return;
        }
        let Some(pane) = self.prompt_pane(&run, &panes) else {
            return;
        };
        let Ok(endpoint) = self.endpoint_for_run(&run) else {
            return;
        };
        if input_would_stall(&run.cli, endpoint.read_agent(&pane.pane_id)).await {
            self.hold_owner_prompt(run_id, RECONNECTING_WAIT);
            return;
        }
        let screen_id = format!("{}:screen", run.id);
        let screen = endpoint.read_screen(
            &pane.pane_id,
            crate::host::RequestIdentity::for_run(&run, &screen_id),
        );
        if let Some(reason) = input_box_hold(&run.cli, screen).await {
            self.hold_owner_prompt(run_id, reason);
            return;
        }
        let claimed = {
            let mut store = self.store.lock().unwrap();
            if self.validate_recorded_endpoint(&store.data, &run).is_err()
                || store
                    .next_deliverable(run_id, crate::state::now_ms())
                    .is_none_or(|d| d.request_id != head.request_id)
            {
                return;
            }
            store.claim_delivery(run_id, &head.request_id)
        };
        let Ok(claimed) = claimed else {
            return;
        };
        // A dropped request must not leave `submitting` behind: the text may
        // already be in the pane.
        let mut guard = PromptDelivery {
            store: &self.store,
            run_id,
            request_id: &claimed.request_id,
            armed: true,
        };
        let (state, detail, turn_mark) = match &endpoint {
            Herdr::Local(_) => match self.herdr.prompt(&pane.pane_id, &claimed.content).await {
                Ok(()) => (
                    DeliveryState::Submitted,
                    "Sent to the terminal; receipt is not confirmed".to_string(),
                    TurnMark::of(&pane),
                ),
                // Fixed text per kind: Herdr's own message could echo the argv.
                Err(e) => match nothing_sent(&e.kind) {
                    Some(detail) => (DeliveryState::Failed, detail, None),
                    None => (DeliveryState::Unknown, PROMPT_UNKNOWN.to_string(), None),
                },
            },
            Herdr::Remote(link) => {
                self.remote_prompt_outcome(&run, link, &claimed.request_id, &claimed.content)
                    .await
            }
        };
        guard.armed = false;
        let mut store = self.store.lock().unwrap();
        if let Some(mark) = turn_mark {
            store.note_turn_mark(run_id, &claimed.request_id, mark);
        }
        store.settle_delivery_forced(run_id, &claimed.request_id, state, &detail);
    }

    /// Why the head cannot be sent right now; `None` when the run is verified idle.
    fn prompt_wait_reason(&self, run: &Run, panes: &[Pane]) -> Option<String> {
        let host_outage = run.host == LOCAL_HOST
            && self
                .store
                .lock()
                .unwrap()
                .data
                .host_outages
                .contains_key(&self.herdr.session);
        let session = self.run_session(run);
        let gate = crate::run_controls::prompt_capability(
            run,
            &crate::run_controls::PromptInputs {
                // The head itself holds the queue; only other uncertain input counts here.
                unresolved_prompt: false,
                host_outage,
                host_offline: self.host_offline(run),
                endpoint: self
                    .endpoint_for_run(run)
                    .map(|_| ())
                    .map_err(|e| format!("{e:#}")),
                panes: Ok(panes),
                session: &session,
            },
        );
        if !gate.enabled {
            return Some(gate.reason);
        }
        let idle = self.prompt_pane(run, panes).is_some();
        (!idle).then(|| "Waiting for the run to be verified idle".to_string())
    }

    fn hold_owner_prompt(&self, run_id: &str, reason: &str) {
        let mut store = self.store.lock().unwrap();
        if let Some(head) = store.waiting_head(run_id) {
            store.note_delivery_wait(run_id, &head.request_id, reason);
        }
    }

    /// Why the pane could not be read at all: a named offline host for a remote
    /// run, otherwise the local Herdr outage.
    fn unobserved_reason(&self, run: &Run) -> String {
        if self.host_offline(run) {
            "Host offline: waiting for the spoke to reconnect".to_string()
        } else {
            "Host outage; waiting for Herdr".to_string()
        }
    }

    /// Send one claimed prompt to a remote run and settle it from evidence.
    /// The spoke journals the key before typing and never types it twice. A
    /// refusal that proves nothing was typed is `failed`. Anything else, such
    /// as a lost reply, asks the spoke what it journalled: a recorded success
    /// is `submitted`, and anything still uncertain is `unknown`. Never resent.
    async fn remote_prompt_outcome(
        &self,
        run: &Run,
        link: &Arc<Link>,
        request_id: &str,
        content: &str,
    ) -> (DeliveryState, String, Option<TurnMark>) {
        let endpoint = Herdr::Remote(link.clone());
        let error = match endpoint.owner_prompt(run, request_id, content).await {
            Ok(mark) => {
                return (
                    DeliveryState::Submitted,
                    "Sent to the terminal; receipt is not confirmed".to_string(),
                    mark,
                )
            }
            Err(error) => error,
        };
        if let Some(detail) = nothing_sent(&error.kind) {
            return (DeliveryState::Failed, detail, None);
        }
        // The reply is lost or ambiguous. The journal on the spoke is the only
        // evidence; an absent entry is not proof, as the request may still arrive.
        match link.outcome(&Herdr::owner_prompt_key(request_id)).await {
            Ok(Outcome::Done(Ok(reply))) => (
                DeliveryState::Submitted,
                "Sent to the terminal; the reply was lost but the spoke recorded the send"
                    .to_string(),
                turn_mark_of(reply),
            ),
            Ok(Outcome::Done(Err(recorded))) => match nothing_sent(&recorded.kind) {
                Some(detail) => (DeliveryState::Failed, detail, None),
                None => (DeliveryState::Unknown, PROMPT_UNKNOWN.to_string(), None),
            },
            _ => (DeliveryState::Unknown, PROMPT_UNKNOWN.to_string(), None),
        }
    }

    /// Settle a submitted prompt from the pane's turn evidence
    /// ([`Store::mark_delivered`]). Observed means a verified matching instance
    /// of the recorded local conversation. Wake suppression (an unsettled
    /// control, an unresolved prompt) does not stop observation. `IdentityLost` means the recorded
    /// pane is gone, reused or reported under another pane ID, so a turn can
    /// never be proven.
    fn observe_prompt_delivery(
        &self,
        run: &Run,
        panes: &[Pane],
        snapshot_ms: u64,
    ) -> PaneObservation {
        let session = self.run_session(run);
        if run.archived_ms.is_some()
            || run.exited_ms.is_some()
            || self.host_offline(run)
            || run.herdr_session != session
            || self.endpoint_for_run(run).is_err()
        {
            return PaneObservation::Unobserved;
        }
        let pane = match crate::verify::matching_instance(run, panes, &session) {
            Ok(pane) => pane,
            Err(v) => {
                let pane_listed = panes
                    .iter()
                    .any(|p| Some(&p.pane_id) == run.pane_id.as_ref());
                return if !pane_listed
                    || matches!(
                        v.state,
                        crate::verify::VerificationState::Gone
                            | crate::verify::VerificationState::Reused
                    ) {
                    PaneObservation::IdentityLost
                } else {
                    PaneObservation::Unobserved
                };
            }
        };
        if let Err(error) = self
            .store
            .lock()
            .unwrap()
            .mark_delivered(&run.id, snapshot_ms, pane)
        {
            eprintln!("could not save prompt delivery: {error:#}");
        }
        PaneObservation::Observed
    }

    /// Saved answers wake only a verified idle instance of the recorded session.
    /// Marking before input gives at-most-once submission even after a restart.
    fn wake_eligible(&self, run: &Run) -> bool {
        // Never type into a pane holding an owner prompt of unknown delivery,
        // or one that is being sent, awaiting its turn or still settling.
        let prompt_blocks = {
            let store = self.store.lock().unwrap();
            store.data.unresolved_prompt(&run.id)
                || store.input_settling(&run.id, crate::state::now_ms())
        };
        !prompt_blocks && run.host == LOCAL_HOST && self.prompt_eligible(run)
    }
    /// The run's own conversation can take typed input from the hub: running,
    /// pinned, unarchived, with a verified endpoint on its own host.
    fn prompt_eligible(&self, run: &Run) -> bool {
        run.archived_ms.is_none()
            && run.exited_ms.is_none()
            && !run.controls_unsettled()
            && self.endpoint_for_run(run).is_ok()
            && run.status == RunStatus::Running
            && run.herdr_session == self.run_session(run)
            && run.agent_session.is_some()
            && run.pane_id.is_some()
            && run.terminal_id.is_some()
    }
    /// The run's pane when it is a verified idle instance on its own host.
    fn prompt_pane(&self, run: &Run, panes: &[Pane]) -> Option<Pane> {
        if !self.prompt_eligible(run)
            || verify(run, panes, &self.run_session(run))
                .controls
                .is_empty()
        {
            return None;
        }
        panes
            .iter()
            .find(|p| {
                Some(&p.pane_id) == run.pane_id.as_ref()
                    && matches!(p.agent_status.as_deref(), Some("idle" | "done"))
            })
            .cloned()
    }
    fn wake_pane(&self, run: &Run, panes: &[Pane]) -> Option<Pane> {
        if !self.wake_eligible(run) || verify(run, panes, &self.herdr.session).controls.is_empty() {
            return None;
        }
        panes
            .iter()
            .find(|p| {
                Some(&p.pane_id) == run.pane_id.as_ref()
                    && matches!(p.agent_status.as_deref(), Some("idle" | "done"))
            })
            .cloned()
    }
    fn note_wake_wait(&self, run_id: &str, reason: Option<&str>) {
        self.store.lock().unwrap().note_wake_wait(run_id, reason);
    }
    /// The input box hold on a remote run that could otherwise be woken. A
    /// spoke too old for the pane view reports none.
    async fn remote_draft_wait(&self, run: &Run) -> Option<&'static str> {
        let panes = self.host_panes(&run.host).await.ok()?;
        let pane = self.prompt_pane(run, &panes)?;
        let endpoint = self.endpoint_for_run(run).ok()?;
        let screen_id = format!("{}:screen", run.id);
        let screen = endpoint.read_screen(
            &pane.pane_id,
            crate::host::RequestIdentity::for_run(run, &screen_id),
        );
        input_box_hold(&run.cli, screen).await
    }
    pub(super) async fn wake_saved_answers(&self) {
        self.prune_wake_claim_failures();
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
        let mut snapshot = None;
        let mut woken = HashSet::new();
        for q in pending {
            if woken.contains(&q.run_id) {
                continue;
            }
            if self.active_waits.lock().unwrap().contains_key(&q.id) {
                self.note_wake_wait(&q.run_id, None);
                continue;
            }
            let Ok(run) = self.recorded_run(&q.run_id) else {
                continue;
            };
            if run.host != LOCAL_HOST {
                // The spoke wakes its own runs; the hub only says why one is held.
                let reason = self.remote_draft_wait(&run).await;
                self.note_wake_wait(&run.id, reason);
                woken.insert(run.id);
                continue;
            }
            if !self.wake_eligible(&run) {
                self.note_wake_wait(&run.id, None);
                continue;
            }
            if snapshot.is_none() {
                snapshot = Some(self.herdr.panes().await);
            }
            let Some(Ok(panes)) = &snapshot else {
                continue;
            };
            if self.wake_pane(&run, panes).is_none() {
                self.note_wake_wait(&run.id, None);
                continue;
            }
            // Scanning busy or ineligible answers never holds owner admission.
            // Once a wake is possible, re-observe under the same input gate as
            // trust and first prompts so another send cannot stale the evidence.
            let _guard = self.interactions.lock().await;
            let Ok(run) = self.recorded_run(&q.run_id) else {
                continue;
            };
            if !self.wake_eligible(&run) || self.active_waits.lock().unwrap().contains_key(&q.id) {
                continue;
            }
            let fresh = self.herdr.panes().await;
            snapshot = Some(fresh.clone());
            let Ok(panes) = fresh else {
                continue;
            };
            let Some(pane) = self.wake_pane(&run, &panes) else {
                continue;
            };
            if input_would_stall(&run.cli, self.herdr.read_agent(&pane.pane_id)).await {
                // One look per run and pass, however many answers it holds.
                self.note_wake_wait(&run.id, None);
                woken.insert(run.id.clone());
                continue;
            }
            if let Some(reason) =
                input_box_hold(&run.cli, self.herdr.read_screen(&pane.pane_id)).await
            {
                self.note_wake_wait(&run.id, Some(reason));
                woken.insert(run.id.clone());
                continue;
            }
            {
                let mut store = self.store.lock().unwrap();
                if !store.question(&q.id).is_some_and(|current| {
                    current.status == QuestionStatus::AnswerSaved && current.wake_outcome.is_none()
                }) {
                    continue;
                }
                if let Err(error) = store.set_wake_outcome(&q.id, InputOutcome::Sending) {
                    self.log_wake_claim_failure(&q.id, &error);
                    continue;
                }
                // The claim saved: a later outage on this question logs again.
                self.wake_claim_failures_logged
                    .lock()
                    .unwrap()
                    .remove(&q.id);
            }
            woken.insert(run.id.clone());
            let prompt=format!("Drover saved the owner's answer to question {}. Call drover_get_answer with question_id \"{}\" to retrieve it; do not ask a new question.",q.id,q.id);
            let outcome = match self.herdr.prompt(&pane.pane_id, &prompt).await {
                Ok(()) => InputOutcome::Submitted,
                Err(_) => InputOutcome::DeliveryUnknown,
            };
            if let Err(error) = self.store.lock().unwrap().set_wake_outcome(&q.id, outcome) {
                eprintln!(
                    "could not save wake outcome {outcome:?}; kept in memory, disk still holds sending until the next save: {error:#}"
                );
            }
            snapshot = None;
        }
    }

    /// Log a failed `Sending` claim, once per question for this process: under
    /// a persistent save failure every tick would otherwise repeat it. Returns
    /// whether it was logged.
    fn log_wake_claim_failure(&self, question_id: &str, error: &anyhow::Error) -> bool {
        if !self
            .wake_claim_failures_logged
            .lock()
            .unwrap()
            .insert(question_id.to_string())
        {
            return false;
        }
        eprintln!(
            "could not save the wake claim for question {question_id}; the wake is skipped until saving works: {error:#}"
        );
        true
    }

    /// Forget the logged failure of every question that is no longer waiting
    /// for a wake claim (answered and delivered, deleted, or already claimed),
    /// so a second outage logs again and the set cannot grow without bound.
    fn prune_wake_claim_failures(&self) {
        let store = self.store.lock().unwrap();
        self.wake_claim_failures_logged
            .lock()
            .unwrap()
            .retain(|id| {
                store.question(id).is_some_and(|q| {
                    q.status == QuestionStatus::AnswerSaved && q.wake_outcome.is_none()
                })
            });
    }
}
