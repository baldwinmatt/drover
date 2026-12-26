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
    /// `config.json` in the legacy layout; unused when `storage` is TOML.
    pub path: PathBuf,
    storage: Storage,
    pub document: Document,
    pub flags: Overrides,
    pub active_restart: Restart,
    pub state_dir: PathBuf,
    /// The `--state-dir` value that selected `state_dir` (none: the default
    /// tiers), for command lines and the service unit the hub shows or checks.
    pub state_dir_flag: Option<PathBuf>,
    /// Owner data: the directory the configuration files are read from.
    pub config_dir: PathBuf,
}
/// Where the owner's configuration is stored.
#[derive(Debug)]
enum Storage {
    /// One `config.json` holding everything (the legacy layout).
    Json,
    /// `config.toml` and `settings.toml`, with auto-close preferences on the
    /// registry's entries. Chosen when either TOML file exists.
    Toml {
        config: PathBuf,
        settings: PathBuf,
        registry: Option<crate::registry::RegistryHandle>,
    },
}
/// Marker left in the state directory when a failed save could not be undone.
pub const ROLLBACK_MARKER: &str = "config-rollback-failed";

impl Settings {
    /// Open the one-directory legacy layout: `config.json` unless TOML files
    /// exist. Production opens the config tier with `open_in`.
    #[cfg(test)]
    pub fn open(dir: &Path, flags: Overrides) -> Result<Self> {
        Self::open_with(dir, dir, flags, None, false)
    }
    /// Open configuration from `config_dir` (owner data). Files are read only
    /// here; the hub is their sole writer afterwards.
    pub fn open_in(
        config_dir: &Path,
        state_dir: &Path,
        flags: Overrides,
        registry: Option<(crate::registry::RegistryHandle, &crate::registry::Registry)>,
    ) -> Result<Self> {
        Self::open_with(config_dir, state_dir, flags, registry, true)
    }
    /// With `prefer_toml`, a config directory with no `config.json` uses the
    /// TOML files (a fresh install); otherwise `config.json` stays in use.
    fn open_with(
        config_dir: &Path,
        state_dir: &Path,
        flags: Overrides,
        registry: Option<(crate::registry::RegistryHandle, &crate::registry::Registry)>,
        prefer_toml: bool,
    ) -> Result<Self> {
        let config_toml = config_dir.join(CONFIG_TOML);
        let settings_toml = config_dir.join(SETTINGS_TOML);
        let path = config_dir.join("config.json");
        let toml =
            config_toml.exists() || settings_toml.exists() || (prefer_toml && !path.exists());
        let (document, storage) = if toml {
            let mut config = Config::default();
            if let Some(text) = read_text(&config_toml)? {
                parse_config_toml(&config_toml, &text, &mut config)?;
            }
            if let Some(text) = read_text(&settings_toml)? {
                config.defaults = parse_settings_toml(&settings_toml, &text)?;
            }
            // The registry was parsed once by the caller; reuse its maps.
            if let Some((_, parsed)) = &registry {
                config.project_auto_close = parsed.project_auto_close.clone();
                config.workstream_auto_close = parsed.workstream_auto_close.clone();
            }
            (
                Document {
                    revision: 0,
                    config,
                },
                Storage::Toml {
                    config: config_toml,
                    settings: settings_toml,
                    registry: registry.map(|(handle, _)| handle),
                },
            )
        } else {
            let document = match std::fs::read(&path) {
                Ok(bytes) => {
                    serde_json::from_slice::<Document>(&bytes).context("reading config.json")?
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Document::default(),
                Err(e) => return Err(e.into()),
            };
            (document, Storage::Json)
        };
        let active = flags
            .validate(&document.config)
            .context("invalid configuration")?;
        Ok(Self {
            path,
            storage,
            document,
            flags,
            active_restart: active.restart,
            state_dir: state_dir.to_path_buf(),
            config_dir: config_dir.to_path_buf(),
            state_dir_flag: None,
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
        match &self.storage {
            Storage::Json => write(&self.path, &next)?,
            Storage::Toml { .. } => self.write_toml(&next.config)?,
        }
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

pub const CONFIG_TOML: &str = "config.toml";
pub const SETTINGS_TOML: &str = "settings.toml";

fn read_text(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostToml {
    id: String,
    target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    herdr_target: Option<HerdrTarget>,
}
#[derive(Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RestartToml {
    listen: SocketAddr,
    herdr_bin: String,
    herdr_session: String,
    ssh_bin: String,
    remote_drover: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    spoke_socket: Option<String>,
}
impl Default for RestartToml {
    fn default() -> Self {
        Restart::default().into()
    }
}
impl From<Restart> for RestartToml {
    fn from(r: Restart) -> Self {
        Self {
            listen: r.listen,
            herdr_bin: r.herdr_bin,
            herdr_session: r.herdr_session,
            ssh_bin: r.ssh_bin,
            remote_drover: r.remote_drover,
            spoke_socket: r.spoke_socket,
        }
    }
}
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct ConfigIn {
    local_target: Option<HerdrTarget>,
    local_target_selected: bool,
    hosts: Vec<HostToml>,
    restart: RestartToml,
    jobs: Option<serde::de::IgnoredAny>,
    web_tunnel: Option<serde::de::IgnoredAny>,
    ledger_backup: Option<serde::de::IgnoredAny>,
}
#[derive(Serialize)]
struct ConfigOut {
    local_target_selected: bool,
    local_target: Option<HerdrTarget>,
    restart: RestartToml,
    hosts: Vec<HostToml>,
}
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct SettingsIn {
    defaults: LaunchDefaults,
    jobs: Option<serde::de::IgnoredAny>,
    web_tunnel: Option<serde::de::IgnoredAny>,
    ledger_backup: Option<serde::de::IgnoredAny>,
}
#[derive(Serialize)]
struct SettingsOut<'a> {
    defaults: &'a LaunchDefaults,
}

fn parse_toml<T: serde::de::DeserializeOwned>(path: &Path, text: &str) -> Result<T> {
    toml_edit::de::from_str(text)
        .map_err(|e| crate::registry::failure(path, text, e.span(), e.message()))
}

#[cfg(test)]
thread_local! {
    /// TOML documents `parse_config_toml` parsed on this thread.
    static CONFIG_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn parse_config_toml(path: &Path, text: &str, config: &mut Config) -> Result<()> {
    #[cfg(test)]
    CONFIG_PARSES.with(|n| n.set(n.get() + 1));
    let document = toml_edit::Document::parse(text)
        .map_err(|e| crate::registry::failure(path, text, e.span(), e.message()))?;
    let parsed: ConfigIn =
        serde::Deserialize::deserialize(toml_edit::de::Deserializer::from(document.clone()))
            .map_err(|e| crate::registry::failure(path, text, e.span(), e.message()))?;
    // Reserved names (`jobs`, `web_tunnel`, `ledger_backup`) are read so they are accepted; they have no effect yet.
    let _ = (&parsed.jobs, &parsed.web_tunnel, &parsed.ledger_backup);
    config.local_target = parsed.local_target;
    config.local_target_selected = parsed.local_target_selected;
    config.restart = Restart {
        listen: parsed.restart.listen,
        herdr_bin: parsed.restart.herdr_bin,
        herdr_session: parsed.restart.herdr_session,
        ssh_bin: parsed.restart.ssh_bin,
        remote_drover: parsed.restart.remote_drover,
        spoke_socket: parsed.restart.spoke_socket,
        state_dir: None,
    };
    let spans: Vec<_> = Some(&document)
        .and_then(|d| d.get("hosts")?.as_array_of_tables())
        .map(|tables| tables.iter().map(|t| t.span()).collect())
        .unwrap_or_default();
    for (index, host) in parsed.hosts.into_iter().enumerate() {
        let span = spans.get(index).cloned().flatten();
        ensure_host_id(path, text, span.clone(), &host.id)?;
        if config
            .hosts
            .insert(
                host.id.clone(),
                Host {
                    target: host.target,
                    herdr_target: host.herdr_target,
                },
            )
            .is_some()
        {
            return Err(crate::registry::failure(
                path,
                text,
                span,
                &format!("duplicate host id `{}`", host.id),
            ));
        }
    }
    Ok(())
}
fn ensure_host_id(
    path: &Path,
    text: &str,
    span: Option<std::ops::Range<usize>>,
    id: &str,
) -> Result<()> {
    if id.trim().is_empty() {
        return Err(crate::registry::failure(
            path,
            text,
            span,
            "a host has an empty `id`",
        ));
    }
    Ok(())
}
fn parse_settings_toml(path: &Path, text: &str) -> Result<LaunchDefaults> {
    let parsed: SettingsIn = parse_toml(path, text)?;
    let _ = (&parsed.jobs, &parsed.web_tunnel, &parsed.ledger_backup);
    Ok(parsed.defaults)
}

fn section(
    document: &mut toml_edit::DocumentMut,
    key: &str,
    wanted: Option<toml_edit::Table>,
    owned: &[&str],
    defaults: &[(&str, &str)],
) -> Result<()> {
    let Some(wanted) = wanted else {
        document.remove(key);
        return Ok(());
    };
    let existed = document.get(key).is_some();
    let mut table = match document.get(key) {
        Some(item) => item
            .as_table()
            .cloned()
            .with_context(|| format!("`{key}` must be a table"))?,
        None => toml_edit::Table::new(),
    };
    crate::registry::merge_table(&mut table, &wanted, owned, defaults);
    if existed || !table.is_empty() {
        document.insert(key, toml_edit::Item::Table(table));
    }
    Ok(())
}

pub(crate) fn render_config_toml(existing: &str, config: &Config) -> Result<String> {
    let mut document: toml_edit::DocumentMut =
        existing.parse().context("config.toml does not parse")?;
    let out = ConfigOut {
        local_target_selected: config.local_target_selected,
        local_target: config.local_target.clone(),
        restart: config.restart.clone().into(),
        hosts: config
            .hosts
            .iter()
            .map(|(id, host)| HostToml {
                id: id.clone(),
                target: host.target.clone(),
                herdr_target: host.herdr_target.clone(),
            })
            .collect(),
    };
    let wanted = toml_edit::ser::to_document(&out)?.into_table();
    crate::registry::merge_table(
        document.as_table_mut(),
        &wanted,
        &["local_target_selected"],
        &[("local_target_selected", "false")],
    );
    let table_of = |key: &str| wanted.get(key).and_then(|i| i.clone().into_table().ok());
    section(
        &mut document,
        "local_target",
        table_of("local_target"),
        &["backend", "session", "socket", "machine"],
        &[],
    )?;
    let restart_defaults = toml_edit::ser::to_document(&RestartToml::default())?.into_table();
    let defaults: Vec<(String, String)> = restart_defaults
        .iter()
        .filter_map(|(k, v)| Some((k.to_string(), crate::registry::bare(v.as_value()?))))
        .collect();
    let defaults: Vec<(&str, &str)> = defaults
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    section(
        &mut document,
        "restart",
        table_of("restart"),
        &[
            "listen",
            "herdr_bin",
            "herdr_session",
            "ssh_bin",
            "remote_drover",
            "spoke_socket",
        ],
        &defaults,
    )?;
    let hosts = wanted
        .get("hosts")
        .and_then(|i| i.clone().into_array_of_tables().ok())
        .map(|t| t.iter().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    if !hosts.is_empty() || document.get("hosts").is_some() {
        crate::registry::rebuild_array(
            &mut document,
            "hosts",
            hosts,
            &["id", "target", "herdr_target"],
            &[],
        )?;
    }
    Ok(document.to_string())
}

pub(crate) fn render_settings_toml(existing: &str, defaults: &LaunchDefaults) -> Result<String> {
    let mut document: toml_edit::DocumentMut =
        existing.parse().context("settings.toml does not parse")?;
    let wanted = toml_edit::ser::to_document(&SettingsOut { defaults })?.into_table();
    let base = toml_edit::ser::to_document(&SettingsOut {
        defaults: &LaunchDefaults::default(),
    })?
    .into_table();
    let base: Vec<(String, String)> = base
        .get("defaults")
        .and_then(|i| i.clone().into_table().ok())
        .map(|t| {
            t.iter()
                .filter_map(|(k, v)| Some((k.to_string(), crate::registry::bare(v.as_value()?))))
                .collect()
        })
        .unwrap_or_default();
    let base: Vec<(&str, &str)> = base.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    section(
        &mut document,
        "defaults",
        wanted
            .get("defaults")
            .and_then(|i| i.clone().into_table().ok()),
        &["agent_kind", "cli", "model", "instructions", "host"],
        &base,
    )?;
    Ok(document.to_string())
}

impl Settings {
    /// Save `config` to the TOML files: only changed files are rewritten, each
    /// atomically, in the order settings, registry, config. A later failure
    /// restores the earlier files' prior bytes. No cross-file transaction is
    /// claimed: if a restore fails too, a marker is left for doctor and the
    /// in-memory settings stay as they were.
    fn write_toml(&self, config: &Config) -> Result<()> {
        let Storage::Toml {
            config: config_path,
            settings: settings_path,
            registry,
        } = &self.storage
        else {
            unreachable!("write_toml needs TOML storage");
        };
        struct Step {
            path: PathBuf,
            prior: Option<Vec<u8>>,
            next: String,
        }
        let mut steps: Vec<Step> = Vec::new();
        fn plan(
            steps: &mut Vec<Step>,
            path: &Path,
            render: &dyn Fn(&str) -> Result<String>,
        ) -> Result<()> {
            let prior = read_text(path)?;
            let next = render(prior.as_deref().unwrap_or(""))?;
            let empty_new = prior.is_none() && next.trim().is_empty();
            if !empty_new && prior.as_deref() != Some(next.as_str()) {
                steps.push(Step {
                    path: path.to_path_buf(),
                    prior: prior.map(String::into_bytes),
                    next,
                });
            }
            Ok(())
        }
        plan(&mut steps, settings_path, &|text| {
            render_settings_toml(text, &config.defaults)
        })?;
        let mut registry_text = None;
        match registry {
            Some(handle) => {
                let file = handle.lock();
                let on_disk = std::fs::read_to_string(&file.path).unwrap_or_default();
                ensure!(
                    on_disk == file.text,
                    "{} changed while the hub was running; restart the hub to load it. Nothing was saved",
                    file.path.display()
                );
                let next = crate::registry::set_auto_close(
                    &file.text,
                    &config.project_auto_close,
                    &config.workstream_auto_close,
                )?;
                if next != file.text {
                    steps.push(Step {
                        path: file.path.clone(),
                        prior: Some(file.text.clone().into_bytes()),
                        next: next.clone(),
                    });
                    registry_text = Some(next);
                }
            }
            None => ensure!(
                config.project_auto_close.is_empty() && config.workstream_auto_close.is_empty(),
                "auto-close preferences are stored in registry.toml, which does not exist"
            ),
        }
        plan(&mut steps, config_path, &|text| {
            render_config_toml(text, config)
        })?;
        let mut written: Vec<usize> = Vec::new();
        for (index, step) in steps.iter().enumerate() {
            let landed = crate::durable::replace(
                &step.path,
                step.next.as_bytes(),
                crate::durable::Temp::Fixed("toml.tmp"),
            )
            .and_then(|replaced| replaced.require_synced());
            if let Err(error) = landed {
                // The failing step may have landed before its sync failed.
                written.push(index);
                let mut failed = Vec::new();
                for &done in written.iter().rev() {
                    let step = &steps[done];
                    let restored = match &step.prior {
                        Some(bytes) => crate::durable::replace(
                            &step.path,
                            bytes,
                            crate::durable::Temp::Fixed("toml.tmp"),
                        )
                        .and_then(|r| r.require_synced()),
                        None => std::fs::remove_file(&step.path)
                            .map_err(anyhow::Error::from)
                            .and_then(|()| crate::sync_parent(&step.path)),
                    };
                    if let Err(restore) = restored {
                        failed.push(format!("{}: {restore:#}", step.path.display()));
                    }
                }
                if !failed.is_empty() {
                    let detail = failed.join("; ");
                    let _ = std::fs::write(
                        self.state_dir.join(ROLLBACK_MARKER),
                        format!("A settings save failed and could not be undone: {detail}\n"),
                    );
                    return Err(error.context(format!(
                        "settings save failed and rollback failed ({detail}); the configuration files may disagree, restart the hub and run drover doctor"
                    )));
                }
                return Err(error);
            }
            written.push(index);
        }
        if let (Some(text), Some(handle)) = (registry_text, registry) {
            handle.lock().text = text;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn toml_dir(config: &str, settings: Option<&str>, registry: Option<&str>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CONFIG_TOML), config).unwrap();
        if let Some(text) = settings {
            std::fs::write(dir.path().join(SETTINGS_TOML), text).unwrap();
        }
        if let Some(text) = registry {
            std::fs::write(dir.path().join("registry.toml"), text).unwrap();
        }
        dir
    }
    fn open_toml(dir: &Path) -> Result<Settings> {
        let registry = crate::registry::RegistryHandle::open(&dir.join("registry.toml"))?;
        Settings::open_in(
            dir,
            dir,
            Default::default(),
            registry.as_ref().map(|(h, r)| (h.clone(), r)),
        )
    }

    #[test]
    fn toml_files_load_and_a_save_keeps_comments_and_reserved_names() {
        let dir = toml_dir(
            "# how I connect\n[restart]\nherdr_session = \"mine\"   # session\n\n[jobs]\nnightly = true\n\n[[hosts]]\nid = \"linux\"\ntarget = \"me@box\"\n",
            Some("[defaults]\ncli = \"claude\"\n"),
            None,
        );
        let mut settings = open_toml(dir.path()).unwrap();
        assert_eq!(settings.document.config.restart.herdr_session, "mine");
        assert_eq!(settings.document.config.hosts["linux"].target, "me@box");
        let mut config = settings.document.config.clone();
        config.defaults.agent_kind = AgentKind::Research;
        config.hosts.get_mut("linux").unwrap().target = "me@other".into();
        settings.save(0, config).unwrap();
        let saved = std::fs::read_to_string(dir.path().join(CONFIG_TOML)).unwrap();
        assert!(saved.starts_with("# how I connect"), "{saved}");
        assert!(
            saved.contains("herdr_session = \"mine\"   # session"),
            "{saved}"
        );
        assert!(saved.contains("[jobs]\nnightly = true"), "{saved}");
        assert!(saved.contains("target = \"me@other\""), "{saved}");
        let defaults = std::fs::read_to_string(dir.path().join(SETTINGS_TOML)).unwrap();
        assert!(defaults.contains("agent_kind = \"research\""), "{defaults}");
        let again = open_toml(dir.path()).unwrap();
        assert_eq!(
            again.document.config.defaults.agent_kind,
            AgentKind::Research
        );
        assert!(!dir.path().join("config.json").exists());
    }

    #[test]
    fn a_missing_toml_means_defaults_and_bad_files_name_file_and_line() {
        let dir = toml_dir("", None, None);
        std::fs::remove_file(dir.path().join(CONFIG_TOML)).unwrap();
        std::fs::write(
            dir.path().join(SETTINGS_TOML),
            "[defaults]\ncli = \"claude\"\n",
        )
        .unwrap();
        assert_eq!(
            open_toml(dir.path()).unwrap().document.config.restart,
            Restart::default()
        );
        for (text, needle) in [
            (
                "[restart]\nherdr_bin = \"herdr\"\ncolour = 1\n",
                "config.toml:3",
            ),
            ("[restart]\nstate_dir = \"/x\"\n", "config.toml:2"),
            (
                "[[hosts]]\nid = \"a\"\ntarget = \"t\"\n\n[[hosts]]\nid = \"a\"\ntarget = \"u\"\n",
                "config.toml:5",
            ),
        ] {
            let dir = toml_dir(text, None, None);
            let error = format!("{:#}", open_toml(dir.path()).unwrap_err());
            assert!(error.contains(needle), "{needle}: {error}");
        }
        let dir = toml_dir("[restart]\nlisten = \"0.0.0.0:1\"\n", None, None);
        let error = format!("{:#}", open_toml(dir.path()).unwrap_err());
        assert!(error.contains("loopback"), "{error}");
    }

    #[test]
    fn startup_parses_registry_and_config_once_each() {
        let registry = "[[projects]]\nid = \"p1\"\nname = \"A\"\nauto_close = true\n";
        let dir = toml_dir(
            "[restart]\nherdr_session = \"mine\"\n\n[[hosts]]\nid = \"linux\"\ntarget = \"me@box\"\n",
            Some("[defaults]\ncli = \"claude\"\n"),
            Some(registry),
        );
        crate::registry::PARSES.with(|n| n.set(0));
        CONFIG_PARSES.with(|n| n.set(0));
        let settings = open_toml(dir.path()).unwrap();
        assert_eq!(crate::registry::PARSES.with(|n| n.get()), 1);
        assert_eq!(CONFIG_PARSES.with(|n| n.get()), 1);
        assert!(settings.document.config.project_auto_close["p1"]);
        assert_eq!(settings.document.config.hosts["linux"].target, "me@box");
    }

    #[test]
    fn config_toml_errors_keep_their_file_line_and_reason_text() {
        let cases = [
            ("[restart]\nherdr_bin = \"herdr\"\ncolour = 1\n", ":3: unknown field `colour`, expected one of `listen`, `herdr_bin`, `herdr_session`, `ssh_bin`, `remote_drover`, `spoke_socket`"),
            ("[restart\nherdr_bin = 1\n", ":1: unclosed table, expected `]`"),
            ("[restart]\nherdr_bin = 3\n", ":2: invalid type: integer `3`, expected a string"),
        ];
        for (text, expected) in cases {
            let dir = toml_dir(text, None, None);
            let error = format!("{:#}", open_toml(dir.path()).unwrap_err());
            let file = dir.path().join(CONFIG_TOML);
            assert_eq!(error, format!("{}{expected}", file.display()));
        }
    }

    #[test]
    fn auto_close_lives_on_registry_entries_and_a_failed_save_restores_earlier_files() {
        let registry = "[[projects]]\nid = \"p1\"\nname = \"A\"\nauto_close = true  # keep\n";
        let dir = toml_dir("", Some("[defaults]\ncli = \"claude\"\n"), Some(registry));
        let mut settings = open_toml(dir.path()).unwrap();
        assert!(settings.document.config.project_auto_close["p1"]);
        let before_settings = std::fs::read(dir.path().join(SETTINGS_TOML)).unwrap();
        let mut config = settings.document.config.clone();
        config.project_auto_close.insert("p1".into(), false);
        config.defaults.agent_kind = AgentKind::Review;
        config.restart.herdr_session = "new".into();
        // Make the last file (config.toml) fail after the first two landed.
        std::fs::create_dir(dir.path().join("config.toml.tmp")).unwrap();
        assert!(settings.save(0, config.clone()).is_err());
        assert_eq!(
            std::fs::read(dir.path().join(SETTINGS_TOML)).unwrap(),
            before_settings
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("registry.toml")).unwrap(),
            registry
        );
        assert_eq!(settings.document.revision, 0, "memory keeps the old state");
        std::fs::remove_dir(dir.path().join("config.toml.tmp")).unwrap();
        settings.save(0, config).unwrap();
        let saved = std::fs::read_to_string(dir.path().join("registry.toml")).unwrap();
        assert!(saved.contains("auto_close = false  # keep"), "{saved}");
        assert_eq!(settings.document.revision, 1);
        assert!(
            settings.save(0, Config::default()).is_err(),
            "stale revision"
        );
    }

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
