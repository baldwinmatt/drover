use super::*;

#[cfg(test)]
mod tests;

impl Hub {
    pub(super) fn settings_view(&self) -> crate::settings::View {
        let settings = self.settings.lock().unwrap();
        let store = self.store.lock().unwrap();
        settings.view_scoped(&store.data)
    }
    pub(super) fn diagnostic_inputs(
        &self,
        host: &str,
    ) -> Result<(Option<crate::herdr::HerdrTarget>, Vec<String>)> {
        let store = self.store.lock().unwrap();
        let target = if host == LOCAL_HOST {
            store.data.local_herdr_target.clone()
        } else {
            store
                .data
                .hosts
                .iter()
                .find(|h| h.id == host)
                .with_context(|| format!("unknown host {host}"))?
                .herdr_target
                .clone()
        };
        let paths = store
            .data
            .projects
            .iter()
            .filter(|p| p.archive.is_none())
            .filter_map(|p| p.checkouts.get(host).cloned())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .take(33)
            .collect::<Vec<_>>();
        Ok((target, paths))
    }
    pub(super) async fn diagnostics_with_timeout(
        &self,
        host: &str,
        budget: Duration,
    ) -> Result<crate::doctor::Report> {
        // Capture before polling the operation. A later settings edit must not
        // relabel a timed-out request with a target it never started checking.
        let revision = self.settings.lock().unwrap().document.revision;
        let (target, checkouts) = self.diagnostic_inputs(host)?;
        match tokio::time::timeout(
            budget,
            self.diagnostics(host, target.clone(), checkouts, revision),
        )
        .await
        {
            Ok(report) => report,
            Err(_) => {
                let mut report = crate::doctor::unavailable(host, target.as_ref(), "Diagnostic request timed out within the 30-second host-route bound; no setup or agent input was attempted. Re-check explicitly.", None);
                for check in &mut report.checks {
                    check.context = "configured host route; request-start target snapshot".into();
                }
                Ok(report)
            }
        }
    }
    pub(super) async fn diagnostics(
        &self,
        host: &str,
        target: Option<crate::herdr::HerdrTarget>,
        checkouts: Vec<String>,
        revision: u64,
    ) -> Result<crate::doctor::Report> {
        use crate::doctor::{bind, inspect_host, inspect_service_environment, unavailable, Report};
        let link = if host == LOCAL_HOST {
            None
        } else {
            Some(
                self.remotes
                    .lock()
                    .unwrap()
                    .get(host)
                    .with_context(|| format!("unknown host {host}"))?
                    .clone(),
            )
        };
        let remedy = link
            .as_ref()
            .map(|l| crate::doctor::remote_version_remedy(&l.cfg.target, &l.cfg.remote_drover));
        let Some(selected) = target.as_ref() else {
            return Ok(unavailable(host,None,"Stored target is unverified; doctor did not select a different session or Local host",remedy));
        };
        if let Err(error) = selected.ensure_supported() {
            return Ok(unavailable(
                host,
                Some(selected),
                &format!("{error:#}"),
                remedy,
            ));
        }
        let checks = if let Some(link) = &link {
            // The spoke rejects the whole request for more than MAX_CHECKOUTS or
            // any path over MAX_PATH_BYTES; filter and cap here and report each
            // omission as the local path does.
            let over_long = checkouts.iter().any(|p| p.len() > crate::MAX_PATH_BYTES);
            let usable: Vec<String> = checkouts
                .iter()
                .filter(|p| p.len() <= crate::MAX_PATH_BYTES)
                .cloned()
                .collect();
            let omitted = usable.len() > crate::MAX_CHECKOUTS;
            let requested = usable.into_iter().take(crate::MAX_CHECKOUTS).collect();
            match link.diagnostic_copy().diagnostics(selected,requested).await {
                Ok(mut checks)=>{
                    if omitted {
                        let mut limit = crate::doctor::checkout_limit_check();
                        limit.target = Some(selected.clone());
                        checks.push(limit);
                    }
                    if over_long {
                        let mut limit = crate::doctor::checkout_path_length_check();
                        limit.target = Some(selected.clone());
                        checks.push(limit);
                    }
                    checks.push(crate::doctor::connection_observation(true));bind(checks,host,Some(selected),Some(&link.cfg.target))},
                Err(error)=>return Ok(unavailable(host,Some(selected),&format!("{}; remote diagnostics were not established. Older spokes may lack this read-only operation; no Local probe or authentication command was substituted",error.message),remedy)),
            }
        } else {
            if self.herdr.target() != *selected {
                return Ok(unavailable(host,Some(selected),"Configured target differs from this running endpoint; no fallback was attempted",remedy));
            }
            let mut checks = inspect_host(
                &self.herdr,
                crate::workflow::SUPPORTED_CLIS.map(str::to_owned).to_vec(),
                checkouts
                    .clone()
                    .into_iter()
                    .map(std::path::PathBuf::from)
                    .collect(),
            )
            .await;
            checks.push(crate::doctor::connection_observation(false));
            let layout = {
                let settings = self.settings.lock().unwrap();
                crate::paths::Layout::for_state(
                    settings.state_dir.clone(),
                    settings.state_dir_flag.clone(),
                )
            };
            checks.extend(inspect_service_environment(&layout, &self.herdr.bin).await);
            bind(checks, host, Some(selected), None)
        };
        let unchanged = self.diagnostic_inputs(host)? == (target.clone(), checkouts)
            && self.settings.lock().unwrap().document.revision == revision
            && link.as_ref().is_none_or(|original| {
                self.remotes
                    .lock()
                    .unwrap()
                    .get(host)
                    .is_some_and(|current| Arc::ptr_eq(original, current))
            });
        if !unchanged {
            return Ok(unavailable(host,target.as_ref(),"Host configuration changed during diagnostics; these observations were discarded. Re-check the selected host.",None));
        }
        Ok(Report::new(checks))
    }

    pub(super) async fn save_settings(
        &self,
        revision: u64,
        config: crate::settings::Config,
    ) -> Result<crate::settings::View> {
        let _admission = self.interactions.lock().await;
        let mut settings = self.settings.lock().unwrap();
        {
            let store = self.store.lock().unwrap();
            anyhow::ensure!(
                config.project_auto_close.keys().all(|id| store
                    .data
                    .projects
                    .iter()
                    .any(|p| &p.id == id)),
                "auto-close project is unknown"
            );
            anyhow::ensure!(
                config.workstream_auto_close.keys().all(|id| store
                    .data
                    .workstreams
                    .iter()
                    .any(|w| &w.id == id)),
                "auto-close workstream is unknown"
            );
        }
        let previous = settings.effective();
        settings.save(revision, config)?;
        let effective = settings.effective();
        // Restart-only paths never affect the running links. Config persistence
        // is the commit point; applying this validated in-memory selection cannot fail.
        let mut live = effective.clone();
        live.restart = settings.active_restart.clone();
        let mut links = self.remotes.lock().unwrap().clone();
        let removed: Vec<_> = links
            .keys()
            .filter(|id| !live.hosts.contains_key(*id))
            .cloned()
            .collect();
        for id in removed {
            if let Some(link) = links.remove(&id) {
                link.retire();
            }
            self.store
                .lock()
                .unwrap()
                .data
                .remote_config_epochs
                .remove(&id);
        }
        for (id, host) in &live.hosts {
            if previous.hosts.get(id) == Some(host) && links.contains_key(id) {
                continue;
            }
            if let Some(old) = links.remove(id) {
                old.retire();
            }
            let cfg = live.remote(id, host);
            links.insert(
                id.clone(),
                configured_link(&self.store, cfg, host.herdr_target.clone()),
            );
        }
        *self.remotes.lock().unwrap() = links;
        let mut store = self.store.lock().unwrap();
        store.data.launch_defaults = live.defaults.clone();
        if previous.local_target != live.local_target
            || previous.local_target_selected != live.local_target_selected
        {
            store.data.local_herdr_target = Some(
                live.local_target
                    .clone()
                    .unwrap_or_else(|| self.herdr.target()),
            );
        }
        Ok(settings.view_scoped(&store.data))
    }
}
