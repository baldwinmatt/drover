use super::*;

#[cfg(test)]
mod tests;

pub(super) struct AuthenticationConfirmation {
    pub(super) request: serde_json::Value,
    pub(super) observation: crate::cli_auth::Observation,
    pub(super) settings: crate::workflow::EffectiveLaunch,
    pub(super) configuration_revision: u64,
    pub(super) created: tokio::time::Instant,
    pub(super) in_flight: bool,
    pub(super) result: Option<serde_json::Value>,
}

tokio::task_local! {
    /// The admission token a confirmed launch's dispatch may consume. Set around
    /// that dispatch only; any other path has none and so no permit.
    pub(super) static ADMISSION_TOKEN: u64;
}

/// Admissions waiting to be taken by a dispatch, per exact launch. Identical
/// launches confirmed at the same moment each hold their own admission, and a
/// dispatch consumes the one granted to it (by token), so one cannot overwrite
/// or consume another's.
#[derive(Default)]
pub(super) struct AuthenticationAdmissions {
    waiting: HashMap<String, Vec<(u64, crate::cli_auth::Observation)>>,
    next_token: u64,
}
impl AuthenticationAdmissions {
    pub(super) fn grant(&mut self, key: &str, observation: crate::cli_auth::Observation) -> u64 {
        let token = self.next_token;
        self.next_token += 1;
        self.waiting
            .entry(key.to_string())
            .or_default()
            .push((token, observation));
        token
    }
    fn take(&mut self, key: &str, token: u64) -> Option<crate::cli_auth::Observation> {
        let waiting = self.waiting.get_mut(key)?;
        let at = waiting.iter().position(|(granted, _)| *granted == token)?;
        let (_, observation) = waiting.remove(at);
        if waiting.is_empty() {
            self.waiting.remove(key);
        }
        Some(observation)
    }
    /// Drop the admission granted under `token` if nothing took it.
    fn release(&mut self, key: &str, token: u64) {
        if let Some(waiting) = self.waiting.get_mut(key) {
            waiting.retain(|(granted, _)| *granted != token);
            if waiting.is_empty() {
                self.waiting.remove(key);
            }
        }
    }
    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }
}

pub(super) struct AuthenticationAdmissionGuard<'a> {
    pub(super) admissions: &'a Mutex<AuthenticationAdmissions>,
    pub(super) key: String,
    pub(super) token: u64,
}
impl Drop for AuthenticationAdmissionGuard<'_> {
    fn drop(&mut self) {
        self.admissions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .release(&self.key, self.token);
    }
}

impl Hub {
    pub(super) fn authentication_operation(req: &Request) -> &'static str {
        match req {
            Request::ContinueRun { expected, .. }
                if expected.action == crate::continuation::Action::Resume =>
            {
                "Resume this recorded conversation; no initial task is resent"
            }
            Request::ContinueRun { .. } => "Start a new conversation linked to the previous run",
            Request::LaunchSource { .. } => "Start a source-seeded conversation",
            Request::LaunchWorkflow { .. } => "Start a workflow conversation",
            _ => "Start a new direct conversation",
        }
    }
    pub(super) fn authentication_scope(req: &Request) -> Option<String> {
        match req {
            Request::LaunchRun { workstream_id, .. } => Some(format!("direct:{workstream_id}")),
            Request::LaunchWorkflow { request_id, .. } => Some(format!("workflow:{request_id}")),
            Request::LaunchSource { request_id, .. } => Some(format!("source:{request_id}")),
            Request::ContinueRun { request_id, .. } => Some(format!("continuation:{request_id}")),
            _ => None,
        }
    }
    pub(super) fn authentication_key(
        scope: &str,
        settings: &crate::workflow::EffectiveLaunch,
    ) -> String {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        use std::hash::{Hash, Hasher};
        serde_json::to_vec(settings).unwrap().hash(&mut hasher);
        format!("{scope}:{:016x}", hasher.finish())
    }
    pub(super) fn take_authentication_admission(
        &self,
        scope: &str,
        settings: &crate::workflow::EffectiveLaunch,
    ) -> Result<()> {
        let key = Self::authentication_key(scope, settings);
        let token = ADMISSION_TOKEN.try_with(|token| *token).ok();
        let admitted = token
            .and_then(|token| {
                self.authentication_admissions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take(&key, token)
            })
            .context(
                "Authentication confirmation is required for this exact launch; preview it first",
            )?;
        anyhow::ensure!(
            admitted.fresh(crate::state::now_ms())
                && !admitted.blocks()
                && admitted.executable.is_some(),
            "Authentication expired or no usable executable was verified; check and preview again"
        );
        anyhow::ensure!(
            self.herdr_for(&settings.host)?.target().as_ref() == Some(&admitted.target),
            "Execution target changed after authentication confirmation; nothing launched"
        );
        if settings.host == LOCAL_HOST {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(admitted.executable.as_ref().unwrap())
                .context("Verified CLI executable is unavailable")?;
            anyhow::ensure!(
                meta.is_file() && meta.permissions().mode() & 0o111 != 0,
                "Verified CLI executable is not usable; nothing launched"
            );
        }
        Ok(())
    }

    pub(super) fn authentication_launch(
        &self,
        req: &Request,
    ) -> Result<Option<crate::workflow::EffectiveLaunch>> {
        match req {
            Request::LaunchRun {
                agent_kind,
                workstream_id,
                cwd,
                cli,
                prompt,
                host,
            } => self
                .direct_launch(
                    workstream_id,
                    cwd,
                    cli.as_deref(),
                    prompt.as_deref(),
                    host.as_deref(),
                    *agent_kind,
                )
                .map(Some),
            Request::LaunchWorkflow {
                request_id,
                expected,
                ..
            } => {
                if self
                    .store
                    .lock()
                    .unwrap()
                    .workflow_request(request_id)
                    .is_some()
                {
                    return Ok(None);
                }
                Ok(Some(expected.as_ref().clone()))
            }
            Request::LaunchSource {
                request_id,
                expected,
            } => {
                if self
                    .store
                    .lock()
                    .unwrap()
                    .source_request(request_id)
                    .is_some()
                {
                    return Ok(None);
                }
                Ok(Some(expected.settings.clone()))
            }
            Request::ContinueRun {
                request_id,
                expected,
            } => {
                if self
                    .store
                    .lock()
                    .unwrap()
                    .accepted_continuation(request_id, expected)?
                    .is_some()
                {
                    return Ok(None);
                }
                Ok(Some(expected.settings.clone()))
            }
            _ => Ok(None),
        }
    }
    pub(super) fn direct_launch(
        &self,
        workstream_id: &str,
        cwd: &str,
        cli: Option<&str>,
        prompt: Option<&str>,
        host: Option<&str>,
        agent_kind: Option<crate::state::AgentKind>,
    ) -> Result<crate::workflow::EffectiveLaunch> {
        let store = self.store.lock().unwrap();
        store.data.ensure_active_workstream(workstream_id)?;
        let defaults = &store.data.launch_defaults;
        let project = store
            .data
            .workstreams
            .iter()
            .find(|w| w.id == workstream_id)
            .and_then(|w| store.data.projects.iter().find(|p| p.id == w.project_id))
            .context("unknown project")?;
        let host = host
            .or(project.default_host.as_deref())
            .unwrap_or(&defaults.host);
        let cwd = if cwd.trim().is_empty() {
            project
                .checkouts
                .get(host)
                .map(String::as_str)
                .with_context(|| {
                    format!("project checkout is missing for host {host}; configure it on the project or enter a working directory")
                })?
        } else {
            cwd
        };
        let cli = cli.unwrap_or(&defaults.cli);
        crate::workflow::supported_cli(cli)?;
        let prompt = prompt.unwrap_or_default().trim().to_string();
        anyhow::ensure!(
            prompt.chars().count() <= crate::state::MAX_TASK_PROMPT,
            "task exceeds {} characters",
            crate::state::MAX_TASK_PROMPT
        );
        let final_prompt = if prompt.is_empty() {
            String::new()
        } else if defaults.instructions.is_empty() {
            prompt.clone()
        } else {
            format!("{}\n\n{prompt}", defaults.instructions)
        };
        Ok(crate::workflow::EffectiveLaunch {
            agent_kind: agent_kind.unwrap_or(defaults.agent_kind),
            workstream_id: workstream_id.into(),
            workflow_id: String::new(),
            workflow_revision: 0,
            workflow_name: "Direct launch".into(),
            host: host.into(),
            cwd: cwd.into(),
            cli: cli.into(),
            model: defaults.model_for(cli).cloned(),
            instructions: defaults.instructions.clone(),
            prompt,
            final_prompt,
        })
    }
    pub(super) async fn authentication_observation(
        &self,
        settings: &crate::workflow::EffectiveLaunch,
        req: Option<&Request>,
        force: bool,
    ) -> Result<crate::cli_auth::Observation> {
        if settings.host != LOCAL_HOST && matches!(req, Some(Request::LaunchRun { .. })) {
            self.preflight_remote_direct(&settings.host, &settings.cwd)
                .await?;
        }
        anyhow::ensure!(
            Path::new(&settings.cwd).is_absolute(),
            "working directory must be an absolute path"
        );
        anyhow::ensure!(
            settings.cwd.len() <= crate::MAX_PATH_BYTES,
            "Authentication checkout exceeds the 4096-byte path limit"
        );
        crate::workflow::supported_cli(&settings.cli)?;
        let endpoint = self.herdr_for(&settings.host)?;
        let target = endpoint
            .target()
            .context("Selected Herdr target is unavailable")?;
        let mut selection = crate::cli_auth::Selection {
            cli: settings.cli.clone(),
            cwd: settings.cwd.clone(),
            model: settings.model.clone(),
            executable: None,
            executable_image: None,
            arguments: Vec::new(),
        };
        if let Some(Request::ContinueRun { expected, .. }) = req {
            if expected.action == crate::continuation::Action::Resume {
                let recorded = self.recorded_run(&expected.run_id)?;
                anyhow::ensure!(
                    recorded.native_session == expected.native_session,
                    "Resume witness changed; preview again"
                );
                let native = recorded
                    .native_session
                    .as_ref()
                    .context("Resume executable is unverified")?;
                let process = native
                    .identity
                    .process
                    .as_ref()
                    .context("Resume process image is unverified")?;
                anyhow::ensure!(
                    process.uid == unsafe { libc::geteuid() }
                        && process.native_kind() == Some("claude"),
                    "Resume execution user or native CLI changed"
                );
                selection.executable = Some(process.executable.clone());
                selection.executable_image = Some(process.image.clone());
                selection.arguments = vec![
                    "--resume".into(),
                    expected
                        .native_session
                        .as_ref()
                        .and_then(|n| n.identity.conversation.clone())
                        .unwrap_or_default(),
                ];
            }
        }
        let observation = match endpoint {
            Herdr::Local(client) => {
                self.authentication
                    .observe(
                        &selection,
                        &settings.host,
                        &target,
                        client.environment_path(),
                        force,
                    )
                    .await
            }
            Herdr::Remote(link) => {
                let unsupported = settings.cli != "claude";
                let fallback = || crate::cli_auth::Observation {
                    status: if unsupported {
                        crate::cli_auth::Status::Unsupported
                    } else {
                        crate::cli_auth::Status::UnableToDetermine
                    },
                    cli: settings.cli.clone(),
                    host: settings.host.clone(),
                    target: target.clone(),
                    context: format!(
                        "Configured remote route; selected checkout {}",
                        settings.cwd
                    ),
                    context_id: crate::random_hex(16),
                    executable: None,
                    observed_ms: crate::state::now_ms(),
                    method: if unsupported {
                        "Not supported on this host".into()
                    } else {
                        "CLI-owned remote Claude status over the selected existing spoke route; no Local fallback".into()
                    },
                    reason: if unsupported {
                        "Not supported on this host".into()
                    } else {
                        "Remote CLI authentication status could not be established within its bounded configured route. No usable executable was verified and nothing was launched".into()
                    },
                    login_command: if unsupported {
                        String::new()
                    } else {
                        crate::cli_auth::login(
                            &settings.cli,
                            Some((&link.cfg.ssh_bin, &link.cfg.target)),
                        )
                    },
                    alternative: false,
                };
                if unsupported {
                    return Ok(fallback());
                }
                if !link.is_connected() {
                    let mut observation = fallback();
                    observation.reason = format!(
                        "host {} is not connected, so nothing was launched; reconnect this host before checking CLI authentication",
                        settings.host
                    );
                    return Ok(observation);
                }
                let mut observed = match link
                    .diagnostic_copy()
                    .authentication(&target, selection, force)
                    .await
                {
                    Ok(value) => value,
                    Err(_) => return Ok(fallback()),
                };
                observed.host = settings.host.clone();
                observed.login_command = crate::cli_auth::login(
                    &settings.cli,
                    Some((&link.cfg.ssh_bin, &link.cfg.target)),
                );
                observed
            }
        };
        Ok(if req.is_some() {
            observation.for_native_launch()
        } else {
            observation
        })
    }
    pub(super) async fn authentication_status(
        &self,
        host: &str,
        force: bool,
    ) -> Result<Vec<crate::cli_auth::Observation>> {
        let cwd = if host == LOCAL_HOST {
            std::env::current_dir()?.to_string_lossy().into_owned()
        } else {
            self.store
                .lock()
                .unwrap()
                .data
                .projects
                .iter()
                .find_map(|p| p.checkouts.get(host).cloned())
                .unwrap_or_else(|| "/".into())
        };
        let mut results = Vec::new();
        for cli in ["claude", "codex", "opencode"] {
            let settings = crate::workflow::EffectiveLaunch {
                agent_kind: Default::default(),
                workstream_id: String::new(),
                workflow_id: String::new(),
                workflow_revision: 0,
                workflow_name: String::new(),
                host: host.into(),
                cwd: cwd.clone(),
                cli: cli.into(),
                model: None,
                instructions: String::new(),
                prompt: String::new(),
                final_prompt: String::new(),
            };
            results.push(
                self.authentication_observation(&settings, None, force)
                    .await?,
            );
        }
        Ok(results)
    }
    pub(super) fn finish_authentication(&self, id: &str, result: Response) -> Response {
        let result = serde_json::to_value(result).unwrap();
        if let Some(value) = self
            .authentication_confirmations
            .lock()
            .unwrap()
            .get_mut(id)
        {
            value.result = Some(result.clone());
            value.in_flight = false;
        }
        Response::AuthenticationResult {
            ok: result["ok"] == true,
            result,
        }
    }
}
