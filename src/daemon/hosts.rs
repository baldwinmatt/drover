use super::*;
use crate::remote_mcp::{RelayReply, RemoteEvent, RemotePayload};

#[cfg(test)]
mod tests;

/// How often each remote host is checked.
pub(super) const HOST_POLL: Duration = Duration::from_secs(2);

fn reconciled_session(run: &Run, tab: &NewTab, start: &Outcome, panes: &[Pane]) -> Option<String> {
    let Outcome::Done(Ok(value)) = start else {
        return None;
    };
    let evidence = serde_json::from_value::<Option<Pane>>(value.clone())
        .ok()
        .flatten()?;
    let expected = run
        .agent_session
        .as_ref()
        .or(evidence.agent_session.as_ref())?;
    if evidence.pane_id != tab.pane_id
        || evidence.terminal_id != tab.terminal_id
        || evidence.agent.as_deref() != Some(run.cli.as_str())
        || run.agent_session.as_ref().is_some_and(|pinned| {
            evidence
                .agent_session
                .as_ref()
                .is_some_and(|observed| observed != pinned)
        })
    {
        return None;
    }
    panes
        .iter()
        .any(|pane| {
            pane.pane_id == tab.pane_id
                && pane.terminal_id == tab.terminal_id
                && pane.agent.as_deref() == Some(run.cli.as_str())
                && pane.agent_session.as_ref() == Some(expected)
        })
        .then(|| expected.clone())
}

pub(super) fn affected_by_outage(run: &Run, host: &str, session: &str, pin: Option<&str>) -> bool {
    run.host == host
        && run.herdr_session == session
        && run.spoke_id.as_deref() == pin
        && run.status != RunStatus::Failed
        && run.archived_ms.is_none()
        && run.completed_ms.is_none()
}

pub(super) fn tracks_local_pane(r: &Run, pane: &Pane, session: &str) -> bool {
    r.host == LOCAL_HOST
        && r.herdr_session == session
        && matches!(r.status, RunStatus::Running | RunStatus::Launching)
        && r.pane_id.as_deref() == Some(pane.pane_id.as_str())
        && r.terminal_id == pane.terminal_id
        && (r.status != RunStatus::Running
            || r.agent_session.is_none()
            || pane.agent_session.is_none()
            || r.agent_session == pane.agent_session)
}

impl Hub {
    /// Report why a remote host cannot be used before its Herdr target is
    /// consulted: a host that has never completed a Hello has no target, and
    /// the owner needs the connectivity reason, not "unverified".
    pub(super) fn ensure_host_connected(&self, host: &str, refusal: &str) -> Result<()> {
        if let Some(link) = self.remotes.lock().unwrap().get(host) {
            if !link.is_connected() {
                anyhow::bail!("{refusal}: {}", link.status().detail);
            }
        }
        Ok(())
    }

    pub(super) async fn preflight_remote_direct(&self, host: &str, cwd: &str) -> Result<()> {
        if let Some(target) = self.configured_herdr_target(host) {
            target.ensure_supported()?;
        }
        self.ensure_host_connected(
            host,
            &format!("host {host} is not connected, so nothing was launched"),
        )?;
        anyhow::ensure!(
            Path::new(cwd).is_absolute(),
            "working directory must be an absolute path"
        );
        let exists = self
            .herdr_for(host)?
            .directory_exists(cwd)
            .await
            .map_err(|error| anyhow::anyhow!(error.message))?;
        anyhow::ensure!(
            exists,
            "working directory does not exist on host {host}: {cwd}"
        );
        Ok(())
    }

    pub(super) fn herdr_for(&self, host: &str) -> Result<Herdr> {
        let endpoint = if host == LOCAL_HOST {
            Herdr::Local(self.herdr.clone())
        } else {
            Herdr::Remote(
                self.remotes
                    .lock()
                    .unwrap()
                    .get(host)
                    .with_context(|| format!("unknown host {host}"))?
                    .clone(),
            )
        };
        let target = self
            .configured_herdr_target(host)
            .context("Herdr target is unverified; no fallback was attempted")?;
        target.ensure_supported()?;
        anyhow::ensure!(
            endpoint.target() == Some(target),
            "Herdr target changed or is unverified; no fallback was attempted"
        );
        Ok(endpoint)
    }

    fn configured_herdr_target(&self, host: &str) -> Option<HerdrTarget> {
        let store = self.store.lock().unwrap();
        if host == LOCAL_HOST {
            store.data.local_herdr_target.clone()
        } else {
            store
                .data
                .hosts
                .iter()
                .find(|h| h.id == host)
                .and_then(|h| h.herdr_target.clone())
        }
    }

    pub(super) async fn host_panes(&self, host: &str) -> Result<Vec<Pane>, HerdrError> {
        let herdr = self.herdr_for(host).map_err(|e| HerdrError {
            kind: "host_unreachable".into(),
            message: e.to_string(),
        })?;
        if let Herdr::Remote(link) = &herdr {
            if !link.is_connected() {
                return Err(HerdrError {
                    kind: "host_unreachable".into(),
                    message: "showing the last known state; host is not connected".into(),
                });
            }
        }
        herdr.panes().await
    }

    pub(super) fn endpoint_for_run(&self, run: &Run) -> Result<Herdr> {
        let endpoint = self.herdr_for(&run.host)?;
        let target = run
            .herdr_target
            .as_ref()
            .context("run target is uncertain; no fallback was attempted")?;
        target.ensure_supported()?;
        anyhow::ensure!(
            endpoint.target().as_ref() == Some(target),
            "run target differs from execution host; no control was sent"
        );
        if let Herdr::Remote(link) = &endpoint {
            if run.spoke_id.is_none() || run.spoke_id != link.pinned() {
                anyhow::bail!("the run belongs to a different or unverified spoke");
            }
        }
        Ok(endpoint)
    }

    /// The Herdr session of the endpoint that runs this run.
    pub(super) fn run_session(&self, run: &Run) -> String {
        self.herdr_for(&run.host)
            .map(|endpoint| endpoint.session())
            // Never the local session: no run can match this, so a remote run
            // without a verified endpoint cannot pass any session comparison.
            .unwrap_or_else(|_| UNRESOLVED_SESSION.to_string())
    }

    /// A remote run whose host has no connected spoke. Owner prompts for it
    /// stay queued, and nothing is sent, until the link returns.
    pub(super) fn host_offline(&self, run: &Run) -> bool {
        run.host != LOCAL_HOST
            && self
                .remotes
                .lock()
                .unwrap()
                .get(&run.host)
                .is_none_or(|link| !link.is_connected())
    }

    pub(super) fn host_views(&self) -> Vec<HostView> {
        let local_outage = self
            .store
            .lock()
            .unwrap()
            .data
            .host_outages
            .get(&self.herdr.session)
            .cloned();
        let affected = |host: &str, session: &str, pin: &Option<String>| {
            self.store
                .lock()
                .unwrap()
                .data
                .runs
                .iter()
                .filter(|r| affected_by_outage(r, host, session, pin.as_deref()))
                .count()
        };
        let local_target = self.store.lock().unwrap().data.local_herdr_target.clone();
        let mut out = vec![HostView {
            id: LOCAL_HOST.into(),
            local: true,
            target: None,
            state: if local_outage.is_some() {
                HostState::Unreachable
            } else {
                HostState::Connected
            },
            detail: if local_outage.is_some() {
                "The local Herdr session is unavailable".into()
            } else {
                String::new()
            },
            spoke_id: None,
            herdr_session: self.herdr.session.clone(),
            herdr_target: local_target,
            last_seen_ms: None,
            down_since_ms: local_outage.as_ref().map(|o| o.started_ms),
            outage: 0,
            affected_runs: affected(LOCAL_HOST, &self.herdr.session, &None),
            warning: false,
        }];
        let links = self.remotes.lock().unwrap().clone();
        for (id, l) in &links {
            let st = l.status();
            let down = matches!(
                st.state,
                HostState::Unreachable | HostState::IdentityMismatch
            );
            let herdr_target = self
                .store
                .lock()
                .unwrap()
                .data
                .hosts
                .iter()
                .find(|h| h.id == *id)
                .and_then(|h| h.herdr_target.clone());
            out.push(HostView {
                id: id.clone(),
                local: false,
                target: Some(l.cfg.target.clone()),
                state: st.state,
                detail: st.detail,
                spoke_id: st.spoke_id,
                herdr_session: st.herdr_session.clone().unwrap_or_default(),
                herdr_target,
                last_seen_ms: st.last_seen_ms,
                down_since_ms: st.down_since_ms,
                outage: st.outage,
                affected_runs: affected(
                    id,
                    st.herdr_session.as_deref().unwrap_or_default(),
                    &l.pinned(),
                ),
                warning: down && st.dismissed_outage != Some(st.outage),
            });
        }
        out
    }

    pub(super) async fn verify_workflow_host(
        &self,
        settings: &crate::workflow::EffectiveLaunch,
    ) -> Result<()> {
        self.ensure_host_connected(&settings.host, "workflow execution host is unavailable")?;
        let endpoint = self.herdr_for(&settings.host)?;
        anyhow::ensure!(
            endpoint
                .directory_exists(&settings.cwd)
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?,
            "project checkout is unavailable on {}: {}",
            settings.host,
            settings.cwd
        );
        Ok(())
    }

    pub(super) async fn sync_remote_host(self: &Arc<Self>, host: &str, link: &Arc<Link>) {
        let Some(spoke) = link.pinned() else { return };
        let Ok(endpoint) = self.herdr_for(host) else {
            return;
        };
        let Some(target) = endpoint.target() else {
            return;
        };
        let session = target.session.clone();
        // Bind the selection, private answer transmit, and event acknowledgment
        // to this exact registered spoke/session. Rebinding cannot retarget a batch.
        let identity = crate::host::RequestIdentity {
            id: "agent-sync",
            spoke: Some(&spoke),
            session: &session,
            target: Some(&target),
        };
        let retired: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .data
            .retired_runs
            .iter()
            .filter(|(_, r)| {
                r.remote_pending
                    && r.host == host
                    && r.spoke_id.as_deref() == Some(spoke.as_str())
                    && r.target.as_ref() == Some(&target)
            })
            .take(crate::remote_mcp::SYNC_ITEMS)
            .map(|(id, _)| id.clone())
            .collect();
        if !retired.is_empty() {
            match link.retire_agents(&identity, retired.clone()).await {
                Ok(()) => {
                    if let Err(error) = self.store.lock().unwrap().complete_retirements(&retired) {
                        eprintln!("Remote retirement acknowledgment pending: {error:#}");
                    }
                }
                Err(error) => eprintln!(
                    "Remote capability retirement pending for {host}: {}",
                    error.message
                ),
            }
        }
        let binding = format!("{spoke}:{session}");
        let (candidates, after) = {
            let store = self.store.lock().unwrap();
            let mut candidates = Vec::new();
            for q in &store.data.questions {
                if store
                    .data
                    .remote_answer_receipts
                    .contains(&format!("{binding}:{}", q.id))
                {
                    continue;
                }
                if q.status == QuestionStatus::Dismissed {
                    continue;
                }
                let Some(answer) = q.answer.clone() else {
                    continue;
                };
                let run = store.data.runs.iter().find(|r| {
                    r.id == q.run_id
                        && r.exited_ms.is_none()
                        && r.control_actions.iter().all(|a| !a.unsettled())
                        && r.archived_ms.is_none()
                        && r.host == host
                        && r.spoke_id.as_deref() == Some(spoke.as_str())
                        && r.herdr_session == session
                        && r.herdr_target.as_ref() == Some(&target)
                });
                let Some(run) = run else { continue };
                candidates.push((
                    crate::remote_mcp::RemoteAnswer {
                        run_id: run.id.clone(),
                        question_id: q.id.clone(),
                        note: q.note.clone(),
                        shared_note: q.shared_note.clone(),
                        batch_id: q.batch_id.clone(),
                        answer,
                    },
                    q.answered_in_own_words(),
                ));
            }
            (
                candidates,
                store
                    .data
                    .remote_sync_cursors
                    .get(&binding)
                    .copied()
                    .unwrap_or(0),
            )
        };
        // A spoke without the capability drops a typed answer yet receipts it,
        // so ask before sending one.
        let typed: Vec<_> = candidates
            .iter()
            .filter(|(_, typed)| *typed)
            .map(|(answer, _)| answer.question_id.clone())
            .collect();
        let takes_typed = if typed.is_empty() {
            None
        } else {
            link.spoke_offers(crate::spoke::OWN_WORDS_ANSWERS).await
        };
        if let Some(takes_typed) = takes_typed {
            self.store
                .lock()
                .unwrap()
                .hold_for_old_spoke(&typed, !takes_typed);
        }
        let mut answers = Vec::new();
        // Held answers stay out of the page so they cannot fill it.
        for (answer, typed) in candidates {
            if typed && takes_typed != Some(true) {
                continue;
            }
            answers.push(answer);
            if answers.len() > crate::remote_mcp::SYNC_ITEMS
                || serde_json::to_vec(&answers).unwrap().len() > crate::remote_mcp::SYNC_BYTES / 2
            {
                answers.pop();
                break;
            }
        }
        let page = match link
            .sync_agents(&identity, Vec::new(), answers, Vec::new(), after)
            .await
        {
            Ok(page) => page,
            Err(e) => {
                eprintln!(
                    "could not sync execution-host MCP for {host}: {}",
                    e.message
                );
                return;
            }
        };
        let mut acks = Vec::new();
        let mut replies = Vec::new();
        let mut reply_bytes = 0;
        for event in page.events {
            // Replies share the acknowledgment's frame; the rest are answered
            // on a later sync.
            if event.payload.relay_id().is_some() && reply_bytes > crate::remote_mcp::SYNC_BYTES {
                continue;
            }
            let mut retired = false;
            let result =
                {
                    let mut store = self.store.lock().unwrap();
                    if store.data.retired_runs.get(&event.run_id).is_some_and(|r| {
                        r.host == host
                            && r.spoke_id.as_deref() == Some(spoke.as_str())
                            && r.target.as_ref() == Some(&target)
                    }) {
                        retired = true;
                        Ok(()) // Retired capability: acknowledge disposal, without importing payload.
                    } else if store.data.runs.iter().any(|run| {
                        run.id == event.run_id && run.herdr_target.as_ref() == Some(&target)
                    }) {
                        store.apply_remote_event(host, &spoke, &session, &event)
                    } else {
                        Err(anyhow::anyhow!("remote event target is missing or changed"))
                    }
                };
            match result {
                Ok(()) => {
                    if !retired {
                        if let Some(reply) = self.answer_relayed(&event).await {
                            reply_bytes += serde_json::to_vec(&reply).map_or(0, |r| r.len());
                            replies.push(reply);
                        }
                    }
                    acks.push(event.id);
                }
                Err(e) => {
                    eprintln!("remote event retained for {host}: {e:#}");
                    continue;
                }
            }
        }
        // Only retire saved answers after the spoke durably receipts them.
        if let Err(e) = self.store.lock().unwrap().checkpoint_remote_sync(
            &binding,
            page.next,
            &page.answer_receipts,
        ) {
            eprintln!("remote MCP receipt checkpoint pending for {host}: {e:#}");
            return;
        }
        if !acks.is_empty() {
            // A lost reply leaves the events unacknowledged, so they are
            // answered again; claims, releases and message IDs are idempotent.
            if let Err(e) = link
                .sync_agents(&identity, acks, Vec::new(), replies, after)
                .await
            {
                eprintln!(
                    "remote MCP acknowledgment pending for {host}: {}",
                    e.message
                );
            }
        }
    }

    /// The reply to an accepted event, when it is a relayed call.
    async fn answer_relayed(&self, event: &RemoteEvent) -> Option<RelayReply> {
        let (request_id, outcome) = match &event.payload {
            RemotePayload::Work {
                request_id,
                repository,
                branch,
                pull_request,
                intent,
            } => {
                let report = self
                    .work(
                        &event.run_id,
                        repository,
                        branch.as_deref(),
                        *pull_request,
                        *intent,
                    )
                    .await;
                (request_id, to_reply(report))
            }
            RemotePayload::Message {
                request_id,
                to_run,
                message_id,
                text,
            } => {
                let receipt = self
                    .send_message(&event.run_id, to_run, message_id, text)
                    .await;
                (request_id, to_reply(receipt))
            }
            RemotePayload::Wait {
                request_id,
                target,
                deadline_seconds,
            } => {
                let receipt = self
                    .register_wait(
                        &event.run_id,
                        target.clone(),
                        *deadline_seconds,
                        Some(request_id),
                    )
                    .await;
                (request_id, to_reply(receipt))
            }
            RemotePayload::CancelWait {
                request_id,
                wait_id,
            } => {
                let receipt = self
                    .store
                    .lock()
                    .unwrap()
                    .cancel_wait(&event.run_id, wait_id);
                (request_id, to_reply(receipt))
            }
            RemotePayload::Withdraw { request_id, target } => {
                let questions = self
                    .store
                    .lock()
                    .unwrap()
                    .withdraw_questions(&event.run_id, target);
                self.answered.notify_waiters();
                (
                    request_id,
                    to_reply(questions.map(|questions| serde_json::json!({"questions":questions}))),
                )
            }
            _ => return None,
        };
        Some(RelayReply {
            request_id: request_id.clone(),
            outcome,
        })
    }

    /// Settle `unknown` runs of a reconnected host from the spoke's journal and
    /// Herdr's live state. Never repeats a launch: an outcome that cannot be
    /// established stays `unknown`. A proven start may resume its unsent task.
    pub(super) async fn reconcile_host(self: &Arc<Self>, host: &str, link: &Arc<Link>) {
        let pinned = link.pinned();
        let observed_target = link.status().herdr_target;
        let server_session = link.status().herdr_session.unwrap_or_default();
        let runs: Vec<Run> = self
            .store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .filter(|r| {
                r.host == host
                    && r.status == RunStatus::Unknown
                    && r.spoke_id == pinned
                    && r.herdr_session == server_session
                    && r.herdr_target.is_some()
                    && r.herdr_target == observed_target
            })
            .cloned()
            .collect();
        let active: HashSet<_> = self
            .store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .filter(|r| r.status == RunStatus::Unknown)
            .map(|r| r.id.clone())
            .collect();
        self.reconcile_retries
            .lock()
            .unwrap()
            .retain(|id, _| active.contains(id));
        for run in runs {
            {
                let now = tokio::time::Instant::now();
                let mut retries = self.reconcile_retries.lock().unwrap();
                if retries.get(&run.id).is_some_and(|(next, _)| *next > now) {
                    continue;
                }
                let delay = retries
                    .get(&run.id)
                    .map(|(_, delay)| (*delay * 2).min(Duration::from_secs(30)))
                    .unwrap_or(HOST_POLL);
                retries.insert(run.id.clone(), (now + delay, delay));
            }

            let Ok(tab) = link.outcome(&format!("{}:tab", run.id)).await else {
                return; // the link dropped again; try next time
            };
            let herdr = Herdr::Remote(link.clone());
            let label = recorded_continuation_label(&run);
            let cli = cli_label(&run.cli);
            let update = |status: RunStatus, detail: String, tab: Option<NewTab>| {
                let same_pane = tab
                    .as_ref()
                    .is_none_or(|t| run.pane_id.as_deref() == Some(t.pane_id.as_str()));
                if run.status == status && run.detail == detail && same_pane {
                    return;
                }
                self.set(&run.id, |r| {
                    r.status = status;
                    r.detail = detail;
                    if let Some(t) = tab {
                        r.pane_id = Some(t.pane_id);
                        r.terminal_id = t.terminal_id;
                    }
                });
            };
            match tab {
                Outcome::Unrecorded => update(
                    RunStatus::Unknown,
                    "Launch outcome unknown: the spoke has no recorded outcome yet. Drover will not repeat this launch".into(),
                    None,
                ),
                Outcome::Done(Err(e)) => {
                    if matches!(e.kind.as_str(),"timeout"|"ambiguous"|"link_lost"|"bad_output"|"signal") {
                        let found=herdr.find_tab_pane(&label).await.ok().flatten();
                        update(RunStatus::Unknown,format!("Launch outcome unknown: tab creation has no confirmed result: {}",e.message),found);
                    } else {update(RunStatus::Failed,format!("Confirmed after reconnecting: the tab was not created: {}",e.message),None);}
                },
                Outcome::Started => {
                    // Created or not, only the live session can say.
                    match herdr.find_tab_pane(&label).await {
                        Ok(Some(t)) => update(
                            RunStatus::Unknown,
                            format!("Launch outcome unknown: the spoke stopped mid-launch. A tab exists; open it to see whether {cli} started."),
                            Some(t),
                        ),
                        Ok(None) => update(
                            RunStatus::Unknown,
                            "Launch outcome unknown: the tab request has no recorded outcome; no tab is visible yet. Drover will not repeat it.".into(),
                            None,
                        ),
                        Err(_) => return,
                    }
                }
                Outcome::Done(Ok(data)) => {
                    let Some(tab)=tab_from(&data) else{continue};
                    // A created terminal never proves that our agent started.
                    // Require a successful recorded start and the same conversation.
                    let start=match link.outcome(&format!("{}:start",run.id)).await {Ok(outcome)=>outcome,Err(_)=>return};
                    let Ok(panes)=herdr.panes().await else{return};
                    let continuity=reconciled_session(&run,&tab,&start,&panes);
                    if let Some(session)=continuity {
                        let session=Some(session);
                        self.set(&run.id,|r|{if r.pin_session(session){r.status=RunStatus::Running;r.detail=format!("{cli} is running in its recorded conversation (confirmed after reconnecting)");r.pane_id=Some(tab.pane_id);r.terminal_id=tab.terminal_id;}});
                        self.resume_first_prompt(&run.id);
                    } else if matches!(&start, Outcome::Done(Err(e)) if e.kind == "agent_pane_busy") {
                        // Herdr refused before starting anything; the live path
                        // records the same refusal as Failed.
                        let message = match &start {
                            Outcome::Done(Err(e)) => e.message.clone(),
                            _ => String::new(),
                        };
                        update(
                            RunStatus::Failed,
                            format!("Agent was not started: {message}"),
                            Some(tab),
                        );
                    } else if matches!(&start, Outcome::Done(Err(e)) if e.kind == "line_limit") {
                        // Herdr refused the line before queuing input; same mapping as live.
                        let message = match &start {
                            Outcome::Done(Err(e)) => e.message.clone(),
                            _ => String::new(),
                        };
                        self.set(&run.id, |r| {
                            record_line_limit_refusal(r, false, &message);
                            r.pane_id = Some(tab.pane_id.clone());
                            r.terminal_id = tab.terminal_id.clone();
                        });
                    } else {
                        let detail = match &start {
                            Outcome::Done(Err(error)) if error.kind != "link_lost" => {
                                if run.detail.is_empty() { format!("Launch outcome unknown: {}", error.message) } else { run.detail.clone() }
                            }
                            _ if run.detail.contains("declined or closed") || run.detail.contains("during startup") => run.detail.clone(),
                            _ => "Launch outcome unknown: recorded start and current conversation continuity are not both verified. Drover will not start it again.".into(),
                        };
                        update(RunStatus::Unknown, detail, Some(tab));
                    }
                }
            }
        }
    }
}

/// A hub answer in the form a relay reply carries.
fn to_reply<T: serde::Serialize>(answer: Result<T>) -> Result<serde_json::Value, String> {
    answer
        .and_then(|value| Ok(serde_json::to_value(value)?))
        .map_err(|error| format!("{error:#}"))
}
