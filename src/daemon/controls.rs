use super::*;
use crate::verify::VerificationState;

#[cfg(test)]
mod tests;

/// One request's text travels as a process argument.
const MAX_PANE_TEXT_BYTES: usize = 16 * 1024;
const MAX_PANE_KEYS: usize = 64;
/// How long Interrupt waits for Claude Code's turn to stop, ending early once
/// this many reads found it stopped with an empty input box.
const INTERRUPT_SETTLE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const INTERRUPT_EMPTY_READS: u32 = 5;
const INTERRUPT_SETTLE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);

struct ControlDelivery<'a> {
    store: &'a Mutex<Store>,
    run_id: &'a str,
    request_id: &'a str,
    armed: bool,
}
impl Drop for ControlDelivery<'_> {
    fn drop(&mut self) {
        if self.armed {
            if let Ok(mut store) = self.store.lock() {
                let _ = store.settle_control(
                    self.run_id,
                    self.request_id,
                    crate::run_controls::Outcome::Uncertain,
                    "Control request was interrupted; reconcile without resending",
                );
            }
        }
    }
}

/// What `pane` shows, read as `run`'s own pane on its host.
pub(super) async fn read_run_screen(
    endpoint: &Herdr,
    run: &Run,
    pane: &str,
) -> Result<String, HerdrError> {
    let id = format!("{}:screen", run.id);
    endpoint
        .read_screen(pane, crate::host::RequestIdentity::for_run(run, &id))
        .await
}

impl Hub {
    pub(super) fn control_proof(&self, run: &Run) -> Option<crate::run_controls::VersionProof> {
        self.client_versions.lock().unwrap().get(run)
    }
    pub(super) async fn observe_mcp_client(
        &self,
        hello: crate::run_controls::ClientHello,
        peer_pid: u32,
        peer_uid: u32,
    ) -> Result<()> {
        let run = self.recorded_run(&hello.run_id)?;
        anyhow::ensure!(
            run.host == LOCAL_HOST && !run.adopted && run.exited_ms.is_none(),
            "No current launched local native instance"
        );
        let executable = self
            .mcp
            .exe
            .to_str()
            .context("Unparseable bridge executable path")?;
        if hello.client.verified_version(&run.cli).is_none() {
            // A client outside the verified table gets no proof, so it needs no
            // host read and no interaction lock: only the same peer and process
            // checks, then its sanitised version is remembered to word the reason.
            anyhow::ensure!(
                hello.bridge.pid == peer_pid
                    && hello.bridge.uid == peer_uid
                    && hello.bridge.parent == hello.native.pid
                    && hello.native.native_kind() == Some(run.cli.as_str()),
                "Unverified native MCP peer"
            );
            hello.bridge.ensure_current()?;
            self.note_native(&run.id, &hello.native);
            hello.native.ensure_foreground(executable)?;
            self.note_unverified_client(&run, &hello.client);
            anyhow::bail!("Native MCP client version has not been live-verified");
        }
        let _guard = self.interactions.lock().await;
        let run = self.recorded_run(&hello.run_id)?;
        // Check actual OS ancestry/foreground before a delayed startup handshake
        // may associate itself with the current native conversation.
        anyhow::ensure!(
            hello.bridge.pid == peer_pid
                && hello.bridge.uid == peer_uid
                && hello.bridge.parent == hello.native.pid
                && hello.native.native_kind() == Some(run.cli.as_str()),
            "Unverified native MCP peer"
        );
        hello.bridge.ensure_current()?;
        self.note_native(&run.id, &hello.native);
        hello.native.ensure_foreground(executable)?;
        if run.agent_session.is_none() {
            self.capture_reporting_session(&run.id).await;
        }
        let run = self.recorded_run(&run.id)?;
        let endpoint = self.endpoint_for_run(&run)?;
        let mut panes = self
            .host_panes(&run.host)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        crate::continuation::candidate_frame(&run, &hello, &mut panes)?;
        matching_instance(&run, &panes, &endpoint.session())
            .map_err(|e| anyhow::anyhow!(e.reason))?;
        let (proof, ids) = {
            let mut store = self.store.lock().unwrap();
            self.validate_recorded_endpoint(&store.data, &run)?;
            let current = store
                .data
                .runs
                .iter()
                .find(|r| r.id == run.id)
                .context("unknown run")?;
            let proof = crate::run_controls::VersionProof::bind(
                hello, current, peer_pid, peer_uid, executable,
            )?;
            let native = crate::continuation::NativeSession {
                identity: proof.identity().clone(),
            };
            if current.native_session.as_ref() != Some(&native) {
                store.update_run(&run.id, |r| r.native_session = Some(native))?;
            }
            let ids = store.data.runs.iter().map(|r| r.id.clone()).collect();
            (proof, ids)
        };
        {
            let mut versions = self.client_versions.lock().unwrap();
            versions.retain_runs(&ids);
            versions.observe(proof);
        }
        // A resumed CLI may report its conversation only after the launch wait
        // gave up (Codex does so on its first turn). While the run is still
        // launching, the launch wait owns the binding.
        let unconfirmed = run
            .continuations
            .last()
            .is_some_and(|a| a.confirmed_ms.is_none());
        if run.status == RunStatus::Unknown && unconfirmed {
            self.confirm_resume_binding(&run.id).await?;
        }
        Ok(())
    }

    fn note_native(&self, run_id: &str, native: &crate::process_identity::ProcessIdentity) {
        // A CLI nested in the run's own group must not displace its leader.
        if native.pid != native.group {
            return;
        }
        self.client_versions
            .lock()
            .unwrap()
            .observe_native(run_id, native.clone());
    }

    /// What keeps a run's CLI from being verified in its terminal: the process its
    /// bridge last reported from, or the one last proved before a hub restart.
    fn foreground_extras(&self, run: &Run) -> Vec<String> {
        let reported = self.client_versions.lock().unwrap().native(&run.id);
        let native = reported.or_else(|| run.native_session.as_ref()?.identity.process.clone());
        let (Some(native), Some(executable)) = (native, self.mcp.exe.to_str()) else {
            return Vec::new();
        };
        native.foreground_extras(executable)
    }

    /// Remember the version an unverified client reported, only to word the
    /// disabled reason. It proves nothing and enables nothing.
    pub(super) fn note_unverified_client(
        &self,
        run: &Run,
        client: &crate::run_controls::ClientInfo,
    ) {
        let ids = self
            .store
            .lock()
            .unwrap()
            .data
            .runs
            .iter()
            .map(|r| r.id.clone())
            .collect();
        let mut versions = self.client_versions.lock().unwrap();
        versions.retain_runs(&ids);
        versions.observe_unverified(run, client);
    }
    pub(super) async fn run_controls(&self, id: &str) -> Result<crate::run_controls::View> {
        let _guard = self.interactions.lock().await;
        self.run_controls_locked(id).await
    }
    fn control_capability(
        run: &Run,
        pane: Option<&Pane>,
        proof: Option<&crate::run_controls::VersionProof>,
        seen: Option<&crate::run_controls::ClientInfo>,
        extras: &[String],
        action: crate::run_controls::Action,
    ) -> crate::run_controls::Capability {
        // Native proof needs a live foreground CLI process, which no test has,
        // and native controls are measured on macOS only. Tests may enable a
        // control only where the real check, judged as on macOS, refused solely
        // for want of that proof; every other real reason stays.
        #[cfg(test)]
        if ENABLE_UNPROVEN_CONTROLS.get() {
            let capability = crate::run_controls::capability_seen(
                run, pane, proof, action, "macos", seen, extras,
            );
            if !capability.enabled
                && pane.is_some()
                && capability.reason.contains("could not be verified")
            {
                return crate::run_controls::Capability {
                    enabled: true,
                    method: Some("test control".into()),
                    reason: "test control".into(),
                };
            }
            return capability;
        }
        crate::run_controls::capability_seen(
            run,
            pane,
            proof,
            action,
            std::env::consts::OS,
            seen,
            extras,
        )
    }
    pub(super) async fn run_controls_locked(&self, id: &str) -> Result<crate::run_controls::View> {
        use crate::run_controls::{Action, Identity, View};
        let (run, panes) = self.observe_run(id).await?;
        let endpoint = self.endpoint_for_run(&run);
        let pane = endpoint
            .as_ref()
            .ok()
            .and_then(|endpoint| panes.as_ref().ok().map(|live| (endpoint, live)))
            .and_then(|(endpoint, live)| matching_instance(&run, live, &endpoint.session()).ok());
        // Recheck process/foreground after asynchronous pane observation. A
        // backgrounded old CLI must not leave even an enabled preview behind.
        let proof = self.control_proof(&run);
        let identity = proof
            .as_ref()
            .map(|p| p.identity().clone())
            .unwrap_or_else(|| Identity::of(&run, "unverified running process".into()));
        let claimed_work = claim_attention(&self.store.lock().unwrap().data, &run);
        let exited_approval_pending = run.pending_exited_approval();
        let native_request_pending = run.pending_native_approval();
        // An owner prompt whose delivery is unknown is uncertain input too.
        let (uncertain_prompt, exit_hold, interrupt_hold) = {
            let store = self.store.lock().unwrap();
            (
                store.data.unresolved_prompt(&run.id),
                store.settling_hold(&run.id, crate::state::now_ms()),
                store.data.typing_hold(&run.id),
            )
        };
        let seen = self.client_versions.lock().unwrap().unverified(&run);
        // Read processes only when the reason can use them.
        let extras = if proof.is_none() && seen.is_none() && pane.is_some() {
            self.foreground_extras(&run)
        } else {
            Vec::new()
        };
        let gated = |action, hold: Option<crate::state::InputHold>| {
            if uncertain_prompt {
                return crate::run_controls::Capability {
                    enabled: false,
                    method: None,
                    reason: "Reconcile uncertain input before another control action".into(),
                };
            }
            let capability = Self::control_capability(
                &run,
                pane,
                proof.as_ref(),
                seen.as_ref(),
                &extras,
                action,
            );
            match hold {
                // No other input may be typed behind input that is still being
                // delivered or settling. Only a control that would otherwise be
                // available shows this reason; an exited, remote, unverified or
                // paneless run keeps its real one.
                Some(hold) if capability.enabled => crate::run_controls::Capability {
                    enabled: false,
                    method: None,
                    reason: hold.reason().into(),
                },
                _ => capability,
            }
        };
        let mut exit = gated(Action::Exit, exit_hold);
        // `/exit` is typed, so it needs a free input box: a draft would be
        // submitted with it, and a menu would swallow it.
        if exit.enabled {
            if let Some(reason) = self.claude_input_hold(&run.cli, &identity).await {
                exit = crate::run_controls::Capability::disabled(reason);
            }
        }
        let exit_unconfirmed = run.exit_unconfirmed(crate::state::now_ms());
        Ok(View {
            identity,
            interrupt: gated(Action::Interrupt, interrupt_hold),
            exit,
            attempts: run.control_actions,
            exited_ms: run.exited_ms,
            claimed_work,
            exited_approval_pending,
            native_request_pending,
            auto_close: run.auto_close,
            exit_unconfirmed,
        })
    }
    pub(super) async fn confirm_control_running(
        &self,
        id: &str,
        request_id: &str,
        expected: crate::run_controls::Identity,
    ) -> Result<crate::run_controls::View> {
        let _guard = self.interactions.lock().await;
        let run = self.recorded_run(id)?;
        anyhow::ensure!(run.exited_ms.is_none(), "The agent was observed exited");
        let endpoint = self.endpoint_for_run(&run)?;
        let panes = self
            .host_panes(&run.host)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        self.endpoint_for_run(&run)?;
        matching_instance(&run, &panes, &endpoint.session())
            .map_err(|v| anyhow::anyhow!(v.reason))?;
        {
            let mut store = self.store.lock().unwrap();
            self.validate_recorded_endpoint(&store.data, &run)?;
            anyhow::ensure!(
                self.control_proof(&run).as_ref().map(|p| p.identity()) == Some(&expected),
                "Running native process/version proof changed before confirmation"
            );
            store.confirm_control_running(id, request_id, &expected)?;
        }
        self.run_controls_locked(id).await
    }
    pub(super) async fn control_run(
        &self,
        id: &str,
        request_id: &str,
        action: crate::run_controls::Action,
        expected: crate::run_controls::Identity,
    ) -> Result<crate::run_controls::View> {
        let _guard = self.interactions.lock().await;
        self.control_run_locked(id, request_id, action, expected, None)
            .await
    }
    pub(super) async fn control_run_locked(
        &self,
        id: &str,
        request_id: &str,
        action: crate::run_controls::Action,
        expected: crate::run_controls::Identity,
        auto_guard: Option<&crate::auto_close::Evaluation>,
    ) -> Result<crate::run_controls::View> {
        use crate::run_controls::{Action, Attempt, Identity, Outcome};
        let run = self.recorded_run(id)?;
        if let Some(previous) = run
            .control_actions
            .iter()
            .find(|a| a.request_id == request_id)
        {
            anyhow::ensure!(
                previous.action == action && previous.identity == expected,
                "control request ID is bound to a different payload"
            );
            return self.run_controls_locked(id).await;
        }
        let preview = self.run_controls_locked(id).await?;
        anyhow::ensure!(
            preview.identity == expected,
            "Run or CLI version changed; refresh before confirming"
        );
        let capability = match action {
            Action::Interrupt => preview.interrupt,
            Action::Exit => preview.exit,
        };
        anyhow::ensure!(capability.enabled, "{}", capability.reason);
        let attempt = Attempt {
            request_id: request_id.into(),
            action,
            identity: expected.clone(),
            method: capability
                .method
                .clone()
                .context("missing verified control method")?,
            outcome: Outcome::Sending,
            at_ms: crate::state::now_ms(),
            detail: "Intent saved before native input".into(),
            owner_confirmed_running_ms: None,
            observed_absent_ms: None,
        };
        {
            let mut store = self.store.lock().unwrap();
            self.validate_recorded_endpoint(&store.data, &run)?;
            store.begin_control(id, attempt)?;
        }
        if action == Action::Exit {
            self.answered.notify_waiters();
        }
        let mut delivery = ControlDelivery {
            store: &self.store,
            run_id: id,
            request_id,
            armed: true,
        };
        // Read ahead of the final check: only a box that was empty beforehand
        // shows that text in it afterwards is the returned prompt.
        let claude_interrupt = action == Action::Interrupt && run.cli == "claude";
        let had_text = if claude_interrupt {
            self.claude_input_has_text(&expected).await
        } else {
            None
        };
        // Final fresh identity/state check after durable intent, immediately before input.
        let ready = async {
            let current = self.recorded_run(id)?;
            anyhow::ensure!(
                Identity::of(&current, expected.cli_version.clone())
                    .with_process(expected.process.clone())
                    == expected,
                "Run identity changed"
            );
            let auto_source = if auto_guard.is_some() {
                Some(self.auto_close_ticket(&current).await)
            } else {
                None
            };
            let endpoint = self.endpoint_for_run(&current)?;
            let panes = self
                .host_panes(&current.host)
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            self.endpoint_for_run(&current)?;
            let pane = matching_instance(&current, &panes, &endpoint.session())
                .map_err(|v| anyhow::anyhow!(v.reason))?;
            anyhow::ensure!(
                action != Action::Exit
                    || (matches!(pane.agent_status.as_deref(), Some("idle" | "done"))
                        && current.awaiting_owner.is_none()),
                "Agent is busy or showing a native approval; interrupt first"
            );
            anyhow::ensure!(
                action != Action::Interrupt || pane.agent_status.as_deref() == Some("working"),
                "The conversation is no longer working; interrupt was not sent"
            );
            anyhow::ensure!(
                self.control_proof(&current).as_ref().map(|p| p.identity()) == Some(&expected),
                "Running native process/version proof changed before input"
            );
            if action == Action::Exit {
                if let Some(reason) = self.claude_input_hold(&current.cli, &expected).await {
                    anyhow::bail!(reason);
                }
            }
            let auto_config = auto_guard.map(|_| self.settings.lock().unwrap().effective());
            let mut store = self.store.lock().unwrap();
            self.validate_recorded_endpoint(&store.data, &current)?;
            store
                .data
                .ensure_active_workstream(&current.workstream_id)?;
            let latest = store
                .data
                .runs
                .iter()
                .find(|r| r.id == id)
                .context("unknown run")?;
            anyhow::ensure!(
                Identity::of(latest, expected.cli_version.clone())
                    .with_process(expected.process.clone())
                    == expected
                    && (action.reaches_archived_run() || latest.archived_ms.is_none()),
                "Run changed after native observation"
            );
            if let Some(guard) = auto_guard {
                anyhow::ensure!(
                    action == Action::Exit
                        && !latest.auto_close.keep_open
                        && latest.auto_close.phase == crate::auto_close::Phase::Closing
                        && latest.auto_close.request_id.as_deref() == Some(request_id),
                    "Auto-close was cancelled or changed"
                );
                let mut candidate = latest.clone();
                candidate
                    .control_actions
                    .retain(|a| a.request_id != request_id);
                let source = auto_source
                    .context("Missing auto-close source check")?
                    .and_then(|evidence| {
                        anyhow::ensure!(
                            evidence
                                .as_ref()
                                .is_none_or(|e| Self::auto_close_evidence_current(&store.data, e)),
                            "Auto-close source changed before Exit"
                        );
                        Ok(evidence)
                    })
                    .map_err(|_| "Authoritative source unavailable or changed".into());
                // Defence in depth: the preview gate and the interactions lock
                // already cover this today. It re-judges every rule, including
                // the input hold, from the state read under this lock, so a
                // later change to either cannot let Exit type behind input.
                let fresh = crate::auto_close::evaluate(
                    &store.data,
                    &candidate,
                    Self::auto_close_enabled(
                        auto_config
                            .as_ref()
                            .context("Missing auto-close preferences")?,
                        &store.data,
                        &candidate,
                    ),
                    &capability,
                    Some(expected.clone()),
                    source,
                    store.input_settling(id, crate::state::now_ms()),
                    crate::state::now_ms(),
                );
                if !fresh.eligible() || !guard.same_context(&fresh) {
                    // The subsequent NotSent outcome must retain the actual
                    // final failed rules/source evidence, not an earlier pass.
                    let mut state = latest.auto_close.clone();
                    state.evaluation = Some(fresh);
                    store.set_auto_close(id, state)?;
                    anyhow::bail!("Auto-close rules, source or identity changed before Exit");
                }
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(error) = ready {
            self.store.lock().unwrap().settle_control(
                id,
                request_id,
                Outcome::NotSent,
                &format!("Refused before sending: {error}"),
            )?;
            delivery.armed = false;
            return self.run_controls_locked(id).await;
        }
        // Remote cells are deliberately disabled until native transport evidence exists.
        let result = match action {
            Action::Exit => {
                self.herdr
                    .prompt(
                        expected.pane_id.as_deref().context("missing pane")?,
                        "/exit",
                    )
                    .await
            }
            Action::Interrupt => {
                self.herdr
                    .send_keys(
                        expected.pane_id.as_deref().context("missing pane")?,
                        &["esc"],
                    )
                    .await
            }
        };
        // Claude Code returns a prompt only to an empty box.
        let no_returned_prompt_left = claude_interrupt
            && result.is_ok()
            && (had_text == Some(true)
                || self
                    .clear_returned_prompt(id, &expected, had_text == Some(false))
                    .await);
        let (outcome, detail) = if result.is_err() {
            (
                Outcome::Uncertain,
                "Native reply lost or refused after admission; never resend automatically",
            )
        } else if claude_interrupt && !no_returned_prompt_left {
            (
                Outcome::Uncertain,
                "Escape was sent, but Claude Code's input box may still hold the prompt; check it in the pane",
            )
        } else {
            (
                Outcome::Submitted,
                "Native input submitted; receipt awaits observation",
            )
        };
        self.store
            .lock()
            .unwrap()
            .settle_control(id, request_id, outcome, detail)?;
        delivery.armed = false;
        self.run_controls_locked(id).await
    }

    async fn claude_input_hold(
        &self,
        cli: &str,
        identity: &crate::run_controls::Identity,
    ) -> Option<&'static str> {
        let pane = identity.pane_id.as_deref()?;
        crate::herdr::input_box_hold(cli, self.herdr.read_screen(pane)).await
    }

    /// Whether the input box of a local Claude Code pane holds text, when it can be told.
    async fn claude_input_has_text(
        &self,
        identity: &crate::run_controls::Identity,
    ) -> Option<bool> {
        let screen = self
            .herdr
            .read_screen(identity.pane_id.as_deref()?)
            .await
            .ok()?;
        crate::herdr::claude_input_holds_text(&screen)
    }

    /// Claude Code puts an interrupted prompt back in its input box when the
    /// turn had shown nothing yet, and the next input typed there would be
    /// appended to it. One Ctrl+C empties the box; on an empty box it only asks
    /// for a second press. True once the stopped conversation's box is seen
    /// empty or Ctrl+C was sent; `may_clear` is false when text found there
    /// could be the owner's own.
    async fn clear_returned_prompt(
        &self,
        id: &str,
        identity: &crate::run_controls::Identity,
        may_clear: bool,
    ) -> bool {
        let Some(pane_id) = identity.pane_id.as_deref() else {
            return false;
        };
        let mut empty_reads = 0;
        let deadline = tokio::time::Instant::now() + INTERRUPT_SETTLE_WAIT;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(INTERRUPT_SETTLE_INTERVAL).await;
            let Ok(run) = self.recorded_run(id) else {
                return false;
            };
            let (Ok(endpoint), Ok(panes)) = (
                self.endpoint_for_run(&run),
                self.host_panes(&run.host).await,
            ) else {
                continue;
            };
            let Ok(pane) = matching_instance(&run, &panes, &endpoint.session()) else {
                return false;
            };
            if !matches!(pane.agent_status.as_deref(), Some("idle" | "done")) {
                continue;
            }
            match self.claude_input_has_text(identity).await {
                Some(true) => {
                    let same_conversation =
                        crate::run_controls::Identity::of(&run, identity.cli_version.clone())
                            .with_process(identity.process.clone())
                            == *identity;
                    return may_clear
                        && same_conversation
                        && matches!(
                            self.herdr.cli_in_foreground(pane_id, "claude").await,
                            Ok(true)
                        )
                        && self.herdr.send_keys(pane_id, &["ctrl+c"]).await.is_ok();
                }
                Some(false) => empty_reads += 1,
                None => {}
            }
            // The returned prompt can be drawn after the turn reads as stopped.
            if empty_reads == INTERRUPT_EMPTY_READS {
                return true;
            }
        }
        false
    }

    /// Re-verify against a fresh snapshot, then focus. A stale or reused pane
    /// never receives the action.
    pub(super) async fn focus(&self, run_id: &str) -> Result<RunView> {
        let run = self.recorded_run(run_id)?;
        let (verification, panes) = self.verify_now(&run).await?;
        if !verification.focusable {
            anyhow::bail!("refused: {} ({})", verification.reason, run.id);
        }
        let pane = run.pane_id.as_deref().unwrap_or_default();
        self.herdr_for(&run.host)?
            .focus_pane(
                pane,
                crate::host::RequestIdentity::for_run(&run, &format!("{}:focus", run.id)),
            )
            .await
            .map_err(|e| anyhow::anyhow!("Herdr could not focus the pane: {}", e.message))?;
        Ok(self.view(run, &Ok(panes)).await)
    }

    /// The screen of a run's verified pane, with the
    /// [`crate::verify::pane_identity`] it was
    /// read under. A pane that is not the run's own, or that now holds another
    /// conversation, is never shown.
    pub(super) async fn read_screen(&self, run_id: &str) -> Result<(String, String)> {
        let run = self.recorded_run(run_id)?;
        let identity = self.verified_identity(&run).await?;
        let pane = run.pane_id.as_deref().unwrap_or_default();
        let screen = read_run_screen(&self.endpoint_for_run(&run)?, &run, pane)
            .await
            .map_err(|e| pane_error("Herdr could not read the pane", &run, e))?;
        // The read names only a pane, whose occupant can change under it.
        anyhow::ensure!(
            self.verified_identity(&run).await? == identity,
            "refused: the pane changed while it was read ({})",
            run.id
        );
        Ok((screen, identity))
    }

    /// Type what the owner typed in the pane view. The pane is verified against
    /// the run's record here, and again on its own host immediately before the
    /// send ([`crate::herdr::HerdrClient::type_into`]).
    pub(super) async fn send_pane_input(
        &self,
        run_id: &str,
        identity: &str,
        text: &str,
        keys: &[String],
    ) -> Result<()> {
        anyhow::ensure!(
            text.len() <= MAX_PANE_TEXT_BYTES && keys.len() <= MAX_PANE_KEYS,
            "too much input at once; send it in smaller pieces"
        );
        // Checked before waiting as well: delivery holds the lock while it
        // types, and input queued behind it would land on what it produced.
        self.require_no_delivery(run_id)?;
        let _guard = self.interactions.lock().await;
        let run = self.recorded_run(run_id)?;
        anyhow::ensure!(
            run.archived_ms.is_none() && run.exited_ms.is_none(),
            "refused: the run is archived or its agent exited ({})",
            run.id
        );
        self.require_no_delivery(&run.id)?;
        // Not `verify_now`: it may restore an agent Herdr no longer reports,
        // which is enough to show a pane but not to type into one.
        let pane = run.pane_id.as_deref().unwrap_or_default();
        let panes = self
            .host_panes(&run.host)
            .await
            .map_err(|e| anyhow::anyhow!("Herdr unavailable: {}", e.message))?;
        let endpoint = self.endpoint_for_run(&run)?;
        ensure_verified(&run, &verify(&run, &panes, &endpoint.session()))?;
        self.validate_recorded_endpoint(&self.store.lock().unwrap().data, &run)?;
        endpoint
            .type_into(
                pane,
                &run.cli,
                identity,
                text,
                keys,
                crate::host::RequestIdentity::for_run(&run, &format!("{}:pane-input", run.id)),
            )
            .await
            .map_err(|e| pane_error("Could not type into the pane", &run, e))
    }

    fn require_no_delivery(&self, run_id: &str) -> Result<()> {
        if let Some(hold) = self.store.lock().unwrap().data.typing_hold(run_id) {
            anyhow::bail!("{}; try again when it finishes", hold.reason());
        }
        Ok(())
    }

    async fn verified_identity(&self, run: &Run) -> Result<String> {
        let (verification, panes) = self.verify_now(run).await?;
        ensure_verified(run, &verification)?;
        Ok(crate::verify::pane_identity(run.pane_id.as_deref(), &panes))
    }

    /// The run checked against a fresh snapshot of its host.
    async fn verify_now(&self, run: &Run) -> Result<(Verification, Vec<Pane>)> {
        let panes = self
            .host_panes(&run.host)
            .await
            .map_err(|e| anyhow::anyhow!("Herdr unavailable: {}", e.message))?;
        let frame = crate::continuation::presence_frame(run, &panes);
        let verification = verify(run, &frame, &self.endpoint_for_run(run)?.session());
        Ok((verification, panes))
    }
}

fn ensure_verified(run: &Run, verification: &Verification) -> Result<()> {
    anyhow::ensure!(
        verification.state == VerificationState::Verified,
        "refused: {} ({})",
        verification.reason,
        run.id
    );
    Ok(())
}

/// The page shows a refusal and an older spoke's reason as they are; anything
/// else says what failed.
fn pane_error(what: &str, run: &Run, error: HerdrError) -> anyhow::Error {
    match error.kind.as_str() {
        "refused" => anyhow::anyhow!("{} ({})", error.message, run.id),
        "spoke_unsupported" => anyhow::anyhow!("{}", error.message),
        _ => anyhow::anyhow!("{what}: {}", error.message),
    }
}
