use super::Hub;
use anyhow::Result;
use std::time::Duration;

fn github_interval(name: &str, default_ms: u64) -> Duration {
    Duration::from_millis(
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default_ms),
    )
}

impl Hub {
    /// One bounded, read-only request for a watch that was just added.
    pub(super) async fn check_added_watch(&self, project_id: &str, repository: &str) {
        let minimum = github_interval("DROVER_GITHUB_MIN_CHECK_MS", 30_000);
        {
            let mut checked = self.github_checked.lock().unwrap();
            let now = std::time::Instant::now();
            checked.retain(|_, at| now.duration_since(*at) < minimum);
            if checked.contains_key(repository) {
                return;
            }
            checked.insert(repository.to_owned(), now);
        }
        let _observation = self.github_observations.lock().await;
        let watch = {
            let store = self.store.lock().unwrap();
            store
                .data
                .artifact_data
                .watches
                .iter()
                .find(|w| w.project_id == project_id && w.repository == repository)
                .cloned()
        };
        let Some(watch) = watch else { return };
        let config_dir = self.settings.lock().unwrap().config_dir.clone();
        let check = match crate::github::GitHub::configured(&config_dir) {
            Ok(client) => {
                let client = client.with_session(self.github_session.clone());
                match tokio::time::timeout(Duration::from_secs(10), client.check_watch(&watch))
                    .await
                {
                    Ok(check) => check,
                    Err(_) => crate::github::WatchCheck {
                        code: Some(crate::github::HealthCode::Timeout),
                        credential_configured: Some(
                            client.credential_configured(&watch.repository),
                        ),
                    },
                }
            }
            Err(_) => crate::github::WatchCheck {
                code: Some(crate::github::HealthCode::ConfigError),
                credential_configured: None,
            },
        };
        let _ = self
            .store
            .lock()
            .unwrap()
            .apply_watch_check(&watch.identity(), check);
    }

    /// A manual press inside the minimum interval returns the current state.
    pub(super) fn github_press_allowed(&self) -> bool {
        let minimum = github_interval("DROVER_GITHUB_MIN_REFRESH_MS", 5_000);
        // Only a failing watch is protected: healthy refreshes stay immediate.
        let failing = self
            .store
            .lock()
            .unwrap()
            .data
            .artifact_data
            .watches
            .iter()
            .any(|w| w.health_code.is_some());
        let mut pressed = self.github_pressed.lock().unwrap();
        let now = std::time::Instant::now();
        if failing && pressed.is_some_and(|at| now.duration_since(at) < minimum) {
            return false;
        }
        *pressed = Some(now);
        true
    }

    pub(super) async fn refresh_github(&self) -> Result<()> {
        let _observation = self.github_observations.lock().await;
        let data = self.store.lock().unwrap().data.clone();
        if data.artifact_data.watches.is_empty()
            && !data.artifact_data.artifacts.iter().any(|a| {
                matches!(
                    a.identity,
                    crate::artifacts::ArtifactIdentity::PullRequest { .. }
                )
            })
        {
            return Ok(());
        }
        let config_dir = self.settings.lock().unwrap().config_dir.clone();
        let client = match crate::github::GitHub::configured(&config_dir) {
            Ok(client) => client,
            Err(error) => {
                self.store
                    .lock()
                    .unwrap()
                    .apply_github(crate::github::SyncResult {
                        pulls: Vec::new(),
                        watches: data
                            .artifact_data
                            .watches
                            .iter()
                            .map(|watch| {
                                (
                                    watch.identity(),
                                    crate::github::WatchCheck {
                                        code: Some(crate::github::HealthCode::ConfigError),
                                        credential_configured: None,
                                    },
                                )
                            })
                            .collect(),
                    })?;
                return Err(error);
            }
        };
        let client = client.with_session(self.github_session.clone());
        let sync = match tokio::time::timeout(Duration::from_secs(20), client.collect(&data)).await
        {
            Ok(sync) => sync,
            Err(_) => {
                let message =
                    "GitHub sync deadline exceeded (20 seconds); last-known observations retained";
                self.store
                    .lock()
                    .unwrap()
                    .apply_github(crate::github::SyncResult {
                        pulls: Vec::new(),
                        watches: data
                            .artifact_data
                            .watches
                            .iter()
                            .map(|watch| {
                                (
                                    watch.identity(),
                                    crate::github::WatchCheck {
                                        code: Some(crate::github::HealthCode::Timeout),
                                        credential_configured: None,
                                    },
                                )
                            })
                            .collect(),
                    })?;
                anyhow::bail!(message);
            }
        };
        self.store.lock().unwrap().apply_github(sync)
    }
}
