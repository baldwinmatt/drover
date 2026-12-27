use super::*;
use crate::verify::VerificationState;

#[cfg(test)]
mod tests;

/// One request's text travels as a process argument.
const MAX_PANE_TEXT_BYTES: usize = 16 * 1024;
const MAX_PANE_KEYS: usize = 64;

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
        drop(store);
        let mut versions = self.client_versions.lock().unwrap();
        versions.retain_runs(&ids);
        versions.observe(proof);
        Ok(())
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
        action: crate::run_controls::Action,
    ) -> crate::run_controls::Capability {
        // Native proof needs a live foreground CLI process, which no test has,
        // and native controls are measured on macOS only. Tests may enable a
        // control only where the real check, judged as on macOS, refused solely
        // for want of that proof; every other real reason stays.
        #[cfg(test)]
        if ENABLE_UNPROVEN_CONTROLS.get() {
            let capability =
                crate::run_controls::capability_seen(run, pane, proof, action, "macos", seen);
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
        crate::run_controls::capability_seen(run, pane, proof, action, std::env::consts::OS, seen)
    }
    pub(super) async fn run_controls_locked(&self, id: &str) -> Result<crate::run_controls::View> {
        use crate::run_controls::{Action, Identity, View};
        let run = self.recorded_run(id)?;
        let panes = self.host_panes(&run.host).await;
        let run = self.record_run_observation(&run, &panes)?;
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
        let gated = |action, hold: Option<crate::state::InputHold>| {
            if uncertain_prompt {
                return crate::run_controls::Capability {
                    enabled: false,
                    method: None,
                    reason: "Reconcile uncertain input before another control action".into(),
                };
            }
            let capability =
                Self::control_capability(&run, pane, proof.as_ref(), seen.as_ref(), action);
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
        let exit_unconfirmed = run.exit_unconfirmed(crate::state::now_ms());
        Ok(View {
            identity,
            interrupt: gated(Action::Interrupt, interrupt_hold),
            exit: gated(Action::Exit, exit_hold),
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
        self.store.lock().unwrap().settle_control(
            id,
            request_id,
            if result.is_ok() {
                Outcome::Submitted
            } else {
                Outcome::Uncertain
            },
            if result.is_ok() {
                "Native input submitted; receipt awaits observation"
            } else {
                "Native reply lost or refused after admission; never resend automatically"
            },
        )?;
        delivery.armed = false;
        self.run_controls_locked(id).await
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
                crate::host::RequestIdentity {
                    id: &format!("{}:focus", run.id),
                    spoke: run.spoke_id.as_deref(),
                    session: &run.herdr_session,
                    target: run.herdr_target.as_ref(),
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!("Herdr could not focus the pane: {}", e.message))?;
        Ok(self.view(run, &Ok(panes)).await)
    }

    /// The screen of a run's verified pane, with the [`pane_identity`] it was
    /// read under. A pane that is not the run's own, or that now holds another
    /// conversation, is never shown.
    pub(super) async fn read_screen(&self, run_id: &str) -> Result<(String, String)> {
        let run = self.recorded_run(run_id)?;
        if run.host != LOCAL_HOST {
            anyhow::bail!("viewing a remote pane is not supported yet");
        }
        let identity = self.verified_identity(&run).await?;
        let screen = self
            .herdr
            .read_screen(run.pane_id.as_deref().unwrap_or_default())
            .await
            .map_err(|e| anyhow::anyhow!("Herdr could not read the pane: {}", e.message))?;
        // The read names only a pane, whose occupant can change under it.
        anyhow::ensure!(
            self.verified_identity(&run).await? == identity,
            "refused: the pane changed while it was read ({})",
            run.id
        );
        Ok((screen, identity))
    }

    /// Type what the owner typed in the pane view. Herdr cannot send on a
    /// condition, so the pane is verified immediately before the send.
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
        if run.host != LOCAL_HOST {
            anyhow::bail!("typing into a remote pane is not supported yet");
        }
        anyhow::ensure!(
            run.archived_ms.is_none() && run.exited_ms.is_none(),
            "refused: the run is archived or its agent exited ({})",
            run.id
        );
        self.require_no_delivery(&run.id)?;
        // Not `verify_now`: it may restore an agent Herdr no longer reports,
        // which is enough to show a pane but not to type into one.
        let pane = run.pane_id.as_deref().unwrap_or_default();
        let (panes, in_foreground) = tokio::join!(
            self.host_panes(&run.host),
            self.herdr.cli_in_foreground(pane, &run.cli)
        );
        let panes = panes.map_err(|e| anyhow::anyhow!("Herdr unavailable: {}", e.message))?;
        let endpoint = self.endpoint_for_run(&run)?;
        ensure_verified(&run, &verify(&run, &panes, &endpoint.session()))?;
        anyhow::ensure!(
            pane_identity(&run, &panes) == identity,
            "refused: the pane or conversation changed ({})",
            run.id
        );
        let in_foreground = in_foreground
            .map_err(|e| anyhow::anyhow!("Herdr could not inspect the pane: {}", e.message))?;
        anyhow::ensure!(
            in_foreground,
            "refused: the agent CLI is not in the pane's foreground ({})",
            run.id
        );
        self.validate_recorded_endpoint(&self.store.lock().unwrap().data, &run)?;
        if !text.is_empty() {
            self.herdr
                .send_text(pane, text)
                .await
                .map_err(|e| anyhow::anyhow!("Herdr could not send the text: {}", e.message))?;
        }
        if !keys.is_empty() {
            let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
            self.herdr
                .send_keys(pane, &keys)
                .await
                .map_err(|e| anyhow::anyhow!("Herdr could not send the keys: {}", e.message))?;
        }
        Ok(())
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
        Ok(pane_identity(run, &panes))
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

/// What the run's pane holds now: pane, terminal and conversation. The live
/// conversation counts even when the run recorded none, or has since adopted it.
fn pane_identity(run: &Run, panes: &[Pane]) -> String {
    let live = panes
        .iter()
        .find(|p| Some(&p.pane_id) == run.pane_id.as_ref());
    serde_json::json!([
        run.pane_id,
        live.and_then(|p| p.terminal_id.as_deref()),
        live.and_then(|p| p.agent_session.as_deref()),
    ])
    .to_string()
}
