use super::*;

#[cfg(test)]
mod tests;

/// How long a launch waits for the owner to answer the trust dialog.
const TRUST_WAIT: Duration = Duration::from_secs(600);
const TRUST_POLL: Duration = Duration::from_secs(1);

/// A dropped connection cancels native delivery. Preserve its uncertainty in
/// the live hub as well as on restart, without permitting another send.
struct TrustDelivery<'a> {
    store: &'a Mutex<Store>,
    run_id: &'a str,
}
impl Drop for TrustDelivery<'_> {
    fn drop(&mut self) {
        if let Ok(mut store) = self.store.lock() {
            let sending = store
                .data
                .runs
                .iter()
                .find(|r| r.id == self.run_id)
                .and_then(|r| r.trust_decision.as_ref())
                .is_some_and(|d| d.outcome == InputOutcome::Sending);
            if sending {
                if let Err(e) = store.update_run(self.run_id, |r| {
                    r.trust_decision.as_mut().unwrap().outcome.submitted(false);
                }) {
                    eprintln!("could not preserve interrupted trust delivery: {e:#}");
                }
            }
        }
    }
}

pub(super) async fn local_trust_keys(
    screen: &str,
    cwd: &str,
    allow: bool,
) -> Option<Vec<&'static str>> {
    if let Some(keys) = trust_keys(screen, cwd, allow) {
        return Some(keys);
    }
    let cwd = cwd.to_owned();
    let resolved = crate::filesystem_probe(move || Ok(std::fs::canonicalize(cwd)?))
        .await
        .ok()?;
    trust_keys(screen, resolved.to_str()?, allow)
}

pub(super) fn trust_id(run: &Run, screen: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    (
        run.id.as_str(),
        run.herdr_session.as_str(),
        &run.terminal_id,
        screen,
    )
        .hash(&mut hash);
    format!("trust_{:016x}", hash.finish())
}

impl Hub {
    pub(super) async fn decide_trust(
        &self,
        run_id: &str,
        request_id: &str,
        allow: bool,
    ) -> Result<RunView> {
        let _guard = self.interactions.lock().await;
        let run = self.recorded_run(run_id)?;
        if run.archived_ms.is_some() {
            anyhow::bail!("Restore this archived run before executing input");
        }
        if run.host != LOCAL_HOST {
            anyhow::bail!("remote native input is unavailable; open the pane");
        }
        self.endpoint_for_run(&run)?;
        if let Some(previous) = &run.trust_decision {
            if previous.request_id != request_id || previous.allow != allow {
                anyhow::bail!("this run already has a different trust decision");
            }
            return Ok(self.view(run, &self.herdr.panes().await).await);
        }
        if run.cli != "claude" || run.awaiting_owner.as_deref() != Some("trust_folder") {
            anyhow::bail!("the trust request expired or is unavailable; open the pane");
        }
        let panes = self
            .herdr
            .panes()
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        if verify(&run, &panes, &self.herdr.session)
            .controls
            .is_empty()
        {
            anyhow::bail!("the run's pane is not verified");
        }
        let pane = run.pane_id.as_deref().unwrap();
        let screen = self
            .herdr
            .read_agent(pane)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        if trust_id(&run, &screen) != request_id {
            anyhow::bail!("the native request changed; refresh before deciding");
        }
        let keys = local_trust_keys(&screen, &run.cwd, allow)
            .await
            .context("the native dialog is no longer addressable; open the pane")?;
        // Save intent before any key is sent, so cancellation/restart cannot repeat input.
        self.store
            .lock()
            .unwrap()
            .begin_trust_decision(run_id, request_id, allow)?;
        let _delivery = TrustDelivery {
            store: &self.store,
            run_id,
        };
        let sent = self.herdr.send_keys(pane, &keys).await.is_ok();
        let updated = self.store.lock().unwrap().update_run(run_id, |r| {
            r.trust_decision.as_mut().unwrap().outcome.submitted(sent)
        })?;
        Ok(self.view(updated, &Ok(panes)).await)
    }

    /// Hold the launch open while Claude Code asks to trust the folder. The
    /// owner answers in the pane (**Open pane**); Drover sees the dialog go.
    pub(super) async fn await_trust(&self, herdr: &Herdr, run: &Run, pane: &str, screen: &str) {
        let subject = if is_repository_trust_dialog(screen) {
            "the repository containing "
        } else {
            ""
        };
        self.set(&run.id, |r| {
            r.awaiting_owner = Some("trust_folder".into());
            r.attention_since_ms = Some(crate::state::now_ms());
            r.detail = format!(
                "Waiting for owner: Claude Code asks whether to trust {subject}{}. Open the pane to answer.",
                r.cwd
            );
        });
        let deadline = tokio::time::Instant::now() + TRUST_WAIT;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(TRUST_POLL).await;
            if self.endpoint_for_run(run).is_err() || herdr.session() != run.herdr_session {
                return self.set(&run.id, |r| {
                    r.status = RunStatus::Unknown;
                    r.awaiting_owner = None;
                    r.detail =
                        "Launch outcome unknown: the execution host identity changed while waiting"
                            .into();
                });
            }
            match herdr.read_agent(pane).await {
                Ok(s) if is_trust_dialog(&s) => {}
                // The dialog is gone: the owner answered. Claude Code may still be
                // starting, so wait until Herdr reports it. A refusal exits the
                // CLI, which the read error below catches.
                Ok(_) => {
                    let recorded = self.recorded_run(&run.id).ok();
                    let live = herdr.panes().await.ok().and_then(|panes| {
                        panes.into_iter().find(|p| {
                            p.pane_id == pane
                                && p.agent.as_deref() == Some("claude")
                                && recorded
                                    .as_ref()
                                    .is_some_and(|r| r.terminal_id == p.terminal_id)
                        })
                    });
                    if let Some(live) = live {
                        if run.continuations.last().is_some_and(|a| {
                            a.preview.action == crate::continuation::Action::Resume
                        }) && (live.agent_session.is_none()
                            || live.agent_session != run.agent_session)
                        {
                            return self.set(&run.id,|r|{r.status=RunStatus::Unknown;r.detail="Resume outcome unknown: original native session was not observed after trust".into();r.awaiting_owner=None;});
                        }
                        return self.set(&run.id, |r| {
                            r.awaiting_owner = None;
                            r.status = RunStatus::Running;
                            r.detail = "Claude Code is ready".into();
                            if !r.pin_session(live.agent_session) {
                                r.status = RunStatus::Unknown;
                                r.detail = "Agent conversation changed during startup".into();
                            }
                            if let Some(decision) = &mut r.trust_decision {
                                decision
                                    .outcome
                                    .observed(decision.allow && r.status == RunStatus::Running);
                            }
                        });
                    }
                }
                // The CLI left the pane (the owner declined, or closed it): stop waiting.
                Err(_) => {
                    let left = matches!(herdr.panes().await, Ok(p)
                        if !p.iter().any(|p| p.pane_id == pane && p.agent.as_deref() == Some("claude")));
                    if left {
                        return self.set(&run.id, |r| {
                            r.awaiting_owner = None;
                            r.status = RunStatus::Unknown;
                            r.detail = "Launch outcome unknown: Claude Code left the pane while waiting on the trust dialog (declined or closed)".into();
                            if let Some(decision)=&mut r.trust_decision { decision.outcome.observed(!decision.allow); }

                        });
                    }
                }
            }
        }
        self.set(&run.id, |r| {
            r.awaiting_owner = None;
            r.status = RunStatus::Unknown;
            r.detail = "Launch outcome unknown: Claude Code did not become ready after the trust dialog in time".into();
        });
    }
}
