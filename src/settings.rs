//! Persisted owner configuration and explicit startup-flag precedence. Live
//! host/default changes are separate from the immutable startup environment.
use crate::{herdr::HerdrTarget, state::AgentKind};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct LaunchDefaults {
    pub agent_kind: AgentKind,
    pub cli: String,
    pub model: Option<String>,
    pub instructions: String,
    pub host: String,
}
impl Default for LaunchDefaults {
    fn default() -> Self {
        Self {
            agent_kind: AgentKind::None,
            cli: "claude".into(),
            model: None,
            instructions: String::new(),
            host: "local".into(),
        }
    }
}
impl LaunchDefaults {
    pub fn model_for(&self, cli: &str) -> Option<&String> {
        (cli == self.cli).then_some(self.model.as_ref()).flatten()
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub target: String,
    /// None preserves first verified enrollment for a migrated host.
    pub herdr_target: Option<HerdrTarget>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Restart {
    pub listen: SocketAddr,
    pub herdr_bin: String,
    pub herdr_session: String,
    pub ssh_bin: String,
    pub remote_drover: String,
    pub spoke_socket: Option<String>,
    /// A proposed destination only. Saving never opens or moves state there.
    pub state_dir: Option<PathBuf>,
}
impl Default for Restart {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:7878".parse().unwrap(),
            herdr_bin: "herdr".into(),
            herdr_session: "default".into(),
            ssh_bin: "ssh".into(),
            remote_drover: "drover".into(),
            spoke_socket: None,
            state_dir: None,
        }
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub local_target: Option<HerdrTarget>,
    /// Distinguishes an explicit Automatic (null) selection from an older
    /// document that never selected Local and must retain migrated identity.
    pub local_target_selected: bool,
    pub hosts: BTreeMap<String, Host>,
    pub defaults: LaunchDefaults,
    pub restart: Restart,
    pub project_auto_close: BTreeMap<String, bool>,
    pub workstream_auto_close: BTreeMap<String, bool>,
}
impl Config {
    pub fn auto_close(&self, project: &str, workstream: &str) -> bool {
        self.workstream_auto_close
            .get(workstream)
            .copied()
            .or_else(|| self.project_auto_close.get(project).copied())
            .unwrap_or(false)
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.hosts.len() <= 100,
            "at most 100 hosts may be configured"
        );
        crate::workflow::supported_cli(&self.defaults.cli)?;
        if let Some(model) = &self.defaults.model {
            crate::workflow::validate_model(&self.defaults.cli, model)?;
        }
        ensure!(
            self.defaults.instructions.chars().count() <= 16000,
            "default instructions exceed 16000 characters"
        );
        ensure!(
            self.defaults.host == "local" || self.hosts.contains_key(&self.defaults.host),
            "default launch host is not configured"
        );
        ensure!(
            self.restart.listen.ip().is_loopback(),
            "listen must be a loopback address; use an SSH tunnel"
        );
        for value in [
            &self.restart.herdr_bin,
            &self.restart.herdr_session,
            &self.restart.ssh_bin,
            &self.restart.remote_drover,
        ] {
            ensure!(
                !value.trim().is_empty()
                    && value.len() <= 1000
                    && !value.chars().any(char::is_control),
                "executable/session settings must be nonempty and contain no control characters"
            );
        }
        ensure!(
            crate::host::is_shell_safe(&self.restart.remote_drover),
            "remote Drover path must be safe for the SSH command"
        );
        if let Some(socket) = &self.restart.spoke_socket {
            ensure!(
                crate::host::is_shell_safe(socket),
                "invalid remote spoke socket path"
            );
        }
        if let Some(dir) = &self.restart.state_dir {
            ensure!(
                dir.is_absolute(),
                "state-directory destination must be absolute"
            );
        }
        if let Some(target) = &self.local_target {
            validate_target(target)?;
        }
        for (id, host) in &self.hosts {
            self.remote(id, host).validate()?;
            if let Some(target) = &host.herdr_target {
                validate_target(target)?;
            }
        }
        Ok(())
    }
    pub fn remote(&self, id: &str, host: &Host) -> crate::host::RemoteConfig {
        crate::host::RemoteConfig {
            id: id.into(),
            target: host.target.clone(),
            ssh_bin: self.restart.ssh_bin.clone(),
            remote_drover: self.restart.remote_drover.clone(),
            spoke_socket: self.restart.spoke_socket.clone(),
        }
    }
}

fn validate_target(target: &HerdrTarget) -> Result<()> {
    ensure!(
        !target.session.trim().is_empty()
            && target.session.len() <= 200
            && !target.session.chars().any(char::is_control),
        "host target session must be nonempty and bounded"
    );
    for value in [&target.socket, &target.machine].into_iter().flatten() {
        ensure!(
            !value.is_empty() && value.len() <= 1000 && !value.chars().any(char::is_control),
            "invalid host target selector"
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Overrides {
    pub hosts: BTreeMap<String, Host>,
    pub listen: Option<SocketAddr>,
    pub herdr_bin: Option<String>,
    pub herdr_session: Option<String>,
    pub ssh_bin: Option<String>,
    pub remote_drover: Option<String>,
    pub spoke_socket: Option<String>,
    pub state_dir: bool,
    pub socket: bool,
}
impl Overrides {
    fn apply(&self, config: &Config) -> Config {
        let mut c = config.clone();
        for (id, host) in &self.hosts {
            c.hosts
                .entry(id.clone())
                .and_modify(|stored| stored.target = host.target.clone())
                .or_insert_with(|| host.clone());
        }
        if let Some(v) = self.listen {
            c.restart.listen = v;
        }
        if let Some(v) = &self.herdr_bin {
            c.restart.herdr_bin = v.clone();
        }
        if let Some(v) = &self.herdr_session {
            c.restart.herdr_session = v.clone();
        }
        if let Some(v) = &self.ssh_bin {
            c.restart.ssh_bin = v.clone();
        }
        if let Some(v) = &self.remote_drover {
            c.restart.remote_drover = v.clone();
        }
        if let Some(v) = &self.spoke_socket {
            c.restart.spoke_socket = Some(v.clone());
        }
        c
    }
    fn validate(&self, config: &Config) -> Result<Config> {
        let mut stored = config.clone();
        for (id, host) in &self.hosts {
            stored
                .hosts
                .entry(id.clone())
                .or_insert_with(|| host.clone());
        }
        stored.validate()?;
        let effective = self.apply(config);
        effective.validate()?;
        Ok(effective)
    }
    pub fn labels(&self) -> BTreeMap<String, String> {
        let mut result = BTreeMap::new();
        for (present, key, flag) in [
            (self.listen.is_some(), "listen", "--listen"),
            (self.herdr_bin.is_some(), "herdr_bin", "--herdr-bin"),
            (
                self.herdr_session.is_some(),
                "herdr_session",
                "--herdr-session",
            ),
            (self.ssh_bin.is_some(), "ssh_bin", "--ssh-bin"),
            (
                self.remote_drover.is_some(),
                "remote_drover",
                "--remote-drover",
            ),
            (
                self.spoke_socket.is_some(),
                "spoke_socket",
                "--spoke-socket",
            ),
            (self.state_dir, "state_dir", "--state-dir"),
            (self.socket, "socket", "--socket"),
        ] {
            if present {
                result.insert(key.into(), flag.into());
            }
        }
        for id in self.hosts.keys() {
            result.insert(format!("host:{id}"), "--host".into());
        }
        result
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Document {
    pub revision: u64,
    pub config: Config,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct View {
    pub revision: u64,
    pub stored: Config,
    pub effective: Config,
    pub active_restart: Restart,
    pub overrides: BTreeMap<String, String>,
    pub pending_restart: bool,
    pub state_dir: PathBuf,
    pub state_directory_guidance: String,
    pub resolved_targets: BTreeMap<String, Option<HerdrTarget>>,
}
#[derive(Debug)]
pub struct Settings {
    pub path: PathBuf,
    pub document: Document,
    pub flags: Overrides,
    pub active_restart: Restart,
    pub state_dir: PathBuf,
}
impl Settings {
    pub fn open(dir: &Path, flags: Overrides) -> Result<Self> {
        let path = dir.join("config.json");
        let document = match std::fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice::<Document>(&bytes).context("reading config.json")?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Document::default(),
            Err(e) => return Err(e.into()),
        };
        let active = flags.validate(&document.config)?;
        Ok(Self {
            path,
            document,
            flags,
            active_restart: active.restart,
            state_dir: dir.to_path_buf(),
        })
    }
    pub fn effective(&self) -> Config {
        self.flags.apply(&self.document.config)
    }
    pub fn view(&self) -> View {
        let effective = self.effective();
        let mut pending = effective.restart.clone();
        pending.state_dir = None;
        let mut active = self.active_restart.clone();
        active.state_dir = None;
        View { revision:self.document.revision, stored:self.document.config.clone(), effective, active_restart:self.active_restart.clone(),overrides:self.flags.labels(),pending_restart:pending!=active,state_dir:self.state_dir.clone(),resolved_targets:BTreeMap::new(),state_directory_guidance:"Finish and exit this hub's active agent runs first, including idle agent CLIs: their run-scoped MCP socket addresses do not move automatically. Stop this hub. Back up the complete state directory privately, then copy every entry into a private destination directory (mode 0700), preserving private file permissions. Reopen explicitly with drover hub --state-dir <destination>, repeating required startup overrides. Verify identities, target pins, configuration and history before retiring the original. Saving a destination never migrates, redirects or reopens state. Starting an empty destination creates a separate hub; never run both copies at once. The current --state-dir selection remains authoritative.".into() }
    }
    /// Deleted scope preferences are inert and disappear from the next saved
    /// configuration. Deletion never pretends to atomically rewrite two files.
    pub fn view_scoped(&self, data: &crate::state::StateData) -> View {
        let mut view = self.view();
        view.resolved_targets
            .insert("local".into(), data.local_herdr_target.clone());
        for host in &data.hosts {
            if view.effective.hosts.contains_key(&host.id) {
                view.resolved_targets
                    .insert(host.id.clone(), host.herdr_target.clone());
            }
        }
        for config in [&mut view.stored, &mut view.effective] {
            config
                .project_auto_close
                .retain(|id, _| data.projects.iter().any(|p| &p.id == id));
            config
                .workstream_auto_close
                .retain(|id, _| data.workstreams.iter().any(|w| &w.id == id));
        }
        view
    }
    pub fn save(&mut self, revision: u64, mut config: Config) -> Result<()> {
        ensure!(
            revision == self.document.revision,
            "settings changed; reload before saving"
        );
        // Some→null is an explicit Automatic choice. Old clients may omit the
        // marker, but may not accidentally discard a previous owner's choice.
        config.local_target_selected |= self.document.config.local_target_selected
            || self.document.config.local_target.is_some()
            || config.local_target.is_some();
        self.flags.validate(&config)?;
        let before = serde_json::to_value(&self.document.config.restart)?;
        let after = serde_json::to_value(&config.restart)?;
        for key in self
            .flags
            .labels()
            .keys()
            .filter(|key| !key.starts_with("host:"))
        {
            if before.get(key).is_some() {
                ensure!(
                    before.get(key) == after.get(key),
                    "{key} is overridden by a startup flag and is read-only"
                );
            }
        }
        for id in self.flags.hosts.keys() {
            ensure!(
                config.hosts.get(id).map(|h| &h.target)
                    == self.document.config.hosts.get(id).map(|h| &h.target)
                    || (!self.document.config.hosts.contains_key(id)
                        && config
                            .hosts
                            .get(id)
                            .is_some_and(|h| h.target == self.flags.hosts[id].target)),
                "host {id} SSH target is overridden by --host and is read-only"
            );
        }
        ensure!(
            config.project_auto_close.len() <= 10000
                && config.workstream_auto_close.len() <= 100000,
            "too many auto-close preferences"
        );
        let next = Document {
            revision: revision
                .checked_add(1)
                .context("settings revision exhausted")?,
            config,
        };
        write(&self.path, &next)?;
        self.document = next;
        Ok(())
    }
}
fn write(path: &Path, value: &Document) -> Result<()> {
    let previous = match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let tmp = path.with_extension("json.tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    if let Err(error) = crate::sync_parent(path) {
        // Do not leave an unsuccessful save selected for the next startup.
        match previous {
            Some(bytes) => {
                let mut restored = std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&tmp)?;
                restored.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                restored.write_all(&bytes)?;
                restored.sync_all()?;
                std::fs::rename(&tmp, path)?;
            }
            None => std::fs::remove_file(path)?,
        }
        crate::sync_parent(path).context("restoring configuration after directory sync failure")?;
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn flags_merge_hosts_and_override_defaults_without_rewriting_stored_values() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::open(dir.path(), Default::default()).unwrap();
        let mut c = Config::default();
        c.restart.herdr_session = "stored".into();
        c.hosts.insert(
            "linux".into(),
            Host {
                target: "stored-linux".into(),
                herdr_target: Some(HerdrTarget::tui("remote")),
            },
        );
        c.hosts.insert(
            "other".into(),
            Host {
                target: "other-linux".into(),
                herdr_target: None,
            },
        );
        settings.save(0, c.clone()).unwrap();
        let flags = Overrides {
            herdr_session: Some("flag".into()),
            hosts: [(
                "linux".into(),
                Host {
                    target: "flag-linux".into(),
                    herdr_target: None,
                },
            )]
            .into(),
            ..Default::default()
        };
        let mut settings = Settings::open(dir.path(), flags).unwrap();
        let view = settings.view();
        assert_eq!(view.effective.restart.herdr_session, "flag");
        assert_eq!(view.stored.restart.herdr_session, "stored");
        assert_eq!(view.effective.hosts["linux"].target, "flag-linux");
        assert_eq!(
            view.effective.hosts["linux"].herdr_target,
            Some(HerdrTarget::tui("remote"))
        );
        assert!(view.effective.hosts.contains_key("other"));
        assert_eq!(view.overrides["herdr_session"], "--herdr-session");
        c.restart.herdr_session = "hidden edit".into();
        assert!(
            settings.save(1, c).is_err(),
            "flag-overridden setting is read-only"
        );
    }
    #[test]
    fn save_is_revision_bound_validated_and_failure_preserves_the_selected_document() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::open(dir.path(), Default::default()).unwrap();
        let mut c = Config::default();
        c.defaults.agent_kind = AgentKind::Research;
        c.restart.herdr_session = "later".into();
        settings.save(0, c.clone()).unwrap();
        assert!(settings.view().pending_restart);
        let disk = std::fs::read(&settings.path).unwrap();
        assert!(settings.save(0, Config::default()).is_err());
        let mut invalid = c.clone();
        invalid.restart.listen = "0.0.0.0:7777".parse().unwrap();
        assert!(settings.save(1, invalid).is_err());
        assert_eq!(std::fs::read(&settings.path).unwrap(), disk);
        std::fs::create_dir(settings.path.with_extension("json.tmp")).unwrap();
        assert!(settings.save(1, Config::default()).is_err());
        assert_eq!(settings.document.revision, 1);
        assert_eq!(settings.document.config, c);
        let settings = Settings::open(dir.path(), Default::default()).unwrap();
        assert_eq!(
            settings.effective().defaults.agent_kind,
            AgentKind::Research
        );
        assert!(
            !settings.view().pending_restart,
            "restart selects saved environment"
        );
        assert!(!settings.effective().auto_close("unknown", "unknown"));
    }
    #[test]
    fn proposed_state_directory_is_never_followed_and_deleted_preferences_are_inert() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("not-created");
        let mut settings = Settings::open(dir.path(), Default::default()).unwrap();
        let mut config = Config::default();
        config.restart.state_dir = Some(destination.clone());
        config.project_auto_close.insert("deleted".into(), true);
        settings.save(0, config).unwrap();
        assert_eq!(settings.state_dir, dir.path());
        assert!(!destination.exists());
        let reopened = Settings::open(dir.path(), Default::default()).unwrap();
        assert_eq!(reopened.state_dir, dir.path());
        assert!(reopened
            .view_scoped(&Default::default())
            .stored
            .project_auto_close
            .is_empty());
        let guidance = &reopened.view().state_directory_guidance;
        for required in [
            "Finish and exit this hub's active agent runs",
            "MCP socket addresses do not move",
            "Stop this hub",
            "complete state directory privately",
            "mode 0700",
            "preserving private file permissions",
            "drover hub --state-dir <destination>",
            "never migrates, redirects or reopens",
            "never run both copies",
        ] {
            assert!(
                guidance.contains(required),
                "missing migration prerequisite: {required}"
            );
        }
    }
    #[test]
    fn default_resolution_freezes_workflow_values_and_preserves_explicit_none() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        store
            .configure_project(
                &p.id,
                None,
                [("local".into(), dir.path().to_string_lossy().into())].into(),
            )
            .unwrap();
        let workflow = store
            .save_workflow(
                &p.id,
                None,
                crate::workflow::WorkflowFields {
                    name: "Inherited".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        store.data.launch_defaults = LaunchDefaults {
            agent_kind: AgentKind::Research,
            cli: "codex".into(),
            model: Some("gpt-fixture".into()),
            instructions: "Default instructions".into(),
            host: "local".into(),
        };
        let options = crate::workflow::LaunchOptions {
            workflow_id: workflow.id,
            prompt: "Task".into(),
            ..Default::default()
        };
        let frozen = crate::workflow::resolve(&store.data, &w.id, &options).unwrap();
        assert_eq!(frozen.agent_kind, AgentKind::Research);
        assert_eq!(frozen.cli, "codex");
        assert_eq!(frozen.model.as_deref(), Some("gpt-fixture"));
        assert_eq!(frozen.final_prompt, "Default instructions\n\nTask");
        let explicit = crate::workflow::resolve(
            &store.data,
            &w.id,
            &crate::workflow::LaunchOptions {
                agent_kind: Some(AgentKind::None),
                cli: Some("claude".into()),
                model: Some(String::new()),
                instructions: Some(String::new()),
                ..options
            },
        )
        .unwrap();
        assert_eq!(explicit.agent_kind, AgentKind::None);
        assert_eq!(explicit.model, None);
        assert_eq!(explicit.final_prompt, "Task");
        store.data.launch_defaults = Default::default();
        assert_eq!(frozen.cli, "codex");
    }
}

#[cfg(test)]
mod durability_tests {
    use super::*;
    #[test]
    fn a_real_directory_sync_error_restores_the_previous_document() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings::open(dir.path(), Default::default()).unwrap();
        let mut config = Config::default();
        config.restart.herdr_session = "first".into();
        settings
            .save(settings.document.revision, config.clone())
            .unwrap();
        let path = dir.path().join("config.json");
        let previous = std::fs::read(&path).unwrap();
        let revision = settings.document.revision;
        config.restart.herdr_session = "second".into();
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            assert!(settings.save(revision, config.clone()).is_err());
        }
        assert_eq!(std::fs::read(&path).unwrap(), previous, "file rolled back");
        assert_eq!(settings.document.revision, revision, "memory rolled back");
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EBADF);
            settings.save(revision, config).unwrap();
        }
        assert_ne!(std::fs::read(&path).unwrap(), previous);
    }
}
