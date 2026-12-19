//! Native, per-user hub ownership. The manager owns process lifetime; Drover
//! owns only its exact generated unit and selected-state installation record.
use crate::paths::Layout;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Manager {
    Launchd,
    Systemd,
}
impl Manager {
    fn current() -> Result<Self> {
        if cfg!(target_os = "macos") {
            Ok(Self::Launchd)
        } else if cfg!(target_os = "linux") {
            Ok(Self::Systemd)
        } else {
            bail!("native user services support macOS and Linux only")
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Installation {
    version: u8,
    generation: String,
    uid: u32,
    manager: Manager,
    label: String,
    unit_path: PathBuf,
    state_dir: PathBuf,
    executable: PathBuf,
    path: String,
    herdr_setting: String,
    herdr_executable: Option<PathBuf>,
    /// The `--state-dir` value that selects `state_dir`, replayed into the unit.
    /// Never stored in the manifest: the caller's selection supplies it.
    #[serde(skip)]
    state_dir_flag: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub installed: bool,
    pub state: String,
    pub manager: String,
    pub label: Option<String>,
    pub unit_path: Option<PathBuf>,
    pub state_dir: PathBuf,
    /// The `--state-dir` value that selects `state_dir`, none for the default tiers.
    pub state_dir_flag: Option<PathBuf>,
    pub config_path: PathBuf,
    pub executable: Option<PathBuf>,
    pub captured_path: Option<String>,
    pub captured_herdr: Option<PathBuf>,
    pub configured_herdr: Option<PathBuf>,
    pub pid: Option<u32>,
    pub generation: Option<String>,
    pub process: Option<crate::process_identity::ProcessIdentity>,
    pub process_epoch: Option<String>,
    pub can_restart: bool,
    pub revision: u64,
    pub warnings: Vec<String>,
    pub last_restart: Option<RestartReceipt>,
}

#[derive(Debug, Clone, Copy)]
pub enum Action {
    Install,
    Uninstall,
    Start,
    Stop,
    Status,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RestartRequest {
    pub request_id: String,
    pub generation: String,
    pub revision: u64,
    pub process: crate::process_identity::ProcessIdentity,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestartReceipt {
    pub request: RestartRequest,
    pub created_ms: u64,
    pub outcome: String,
    pub detail: String,
}

#[derive(Debug)]
struct Native {
    loaded: bool,
    owned: bool,
    pid: Option<u32>,
    state: String,
    problem: Option<&'static str>,
}
impl Native {
    fn can_restart_process(&self, current_pid: u32) -> bool {
        self.loaded
            && self.owned
            && self.pid == Some(current_pid)
            && self.state == "running"
            && self.problem.is_none()
    }
}

fn uid() -> u32 {
    // SAFETY: geteuid has no arguments and does not modify process state.
    unsafe { libc::geteuid() }
}
fn label(dir: &Path) -> String {
    let input = format!("{}:{}", uid(), dir.display());
    format!("org.drover.hub.{}", &fingerprint(input.as_bytes())[..32])
}
fn fingerprint(bytes: &[u8]) -> String {
    crate::sha256_hex(bytes)
}
fn bounded(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && value.len() <= 32768 && !value.chars().any(char::is_control),
        "service paths/environment must be nonempty, bounded and contain no control characters"
    );
    Ok(())
}
fn text(path: &Path) -> Result<&str> {
    let value = path.to_str().context("service paths must be UTF-8")?;
    bounded(value)?;
    Ok(value)
}
fn manifest(dir: &Path) -> PathBuf {
    dir.join("service.json")
}
fn read_owned(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == uid(),
        "service file is not an owned regular file"
    );
    ensure!(
        metadata.len() <= 16 * 1024 * 1024,
        "service file is too large"
    );
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}
fn optional_owned(path: &Path) -> Result<Option<Vec<u8>>> {
    match read_owned(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let previous = optional_owned(path)?;
    let temporary = path.with_extension(format!("tmp-{}", crate::random_hex(8)));
    crate::durable::replace_restoring(
        path,
        bytes,
        previous.as_deref(),
        &temporary,
        "restoring service record after directory sync failure",
    )
}
fn executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
fn resolve(program: &str, path: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let candidate = Path::new(program);
        return (candidate.is_absolute() && executable(candidate))
            .then(|| std::fs::canonicalize(candidate).ok())
            .flatten();
    }
    std::env::split_paths(path).find_map(|dir| {
        // A service must not depend on the invoking terminal's cwd.
        if !dir.is_absolute() {
            return None;
        }
        let candidate = dir.join(program);
        executable(&candidate)
            .then(|| std::fs::canonicalize(candidate).ok())
            .flatten()
    })
}
fn capture_path(raw: &str, cwd: &Path) -> Result<String> {
    let directories = std::env::split_paths(raw).map(|dir| {
        if dir.is_absolute() {
            dir
        } else {
            cwd.join(dir)
        }
    });
    let value = std::env::join_paths(directories)?
        .into_string()
        .map_err(|_| anyhow::anyhow!("captured PATH must be UTF-8"))?;
    bounded(&value)?;
    Ok(value)
}
fn unit_path(manager: Manager, name: &str) -> Result<PathBuf> {
    let home =
        PathBuf::from(std::env::var_os("HOME").context("HOME is required for a user service")?);
    ensure!(home.is_absolute(), "HOME must be absolute");
    Ok(match manager {
        Manager::Launchd => home
            .join("Library/LaunchAgents")
            .join(format!("{name}.plist")),
        Manager::Systemd => {
            let config = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"));
            ensure!(config.is_absolute(), "XDG_CONFIG_HOME must be absolute");
            config.join("systemd/user").join(format!("{name}.service"))
        }
    })
}

fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
fn unit_string(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}
fn unit_directory(value: &str) -> String {
    // WorkingDirectory is a scalar, not an ExecStart/Environment word: v255
    // does not unquote or C-unescape it. The suffix prevents config whitespace
    // trimming and backslash continuation; path normalization removes it.
    format!("{}/.", value.replace('%', "%%"))
}
impl Installation {
    fn render(&self) -> Result<String> {
        let binary = text(&self.executable)?;
        let dir = text(&self.state_dir)?;
        let flag = self.state_dir_flag.as_deref().map(text).transpose()?;
        let mut args = vec![binary, "hub"];
        if let Some(flag) = flag {
            args.extend(["--state-dir", flag]);
        }
        args.extend(["--service-generation", &self.generation]);
        let captured_herdr = self
            .herdr_executable
            .as_deref()
            .map(text)
            .transpose()?
            .unwrap_or("");
        let environment = [
            ("PATH", self.path.as_str()),
            ("DROVER_SERVICE_HERDR", captured_herdr),
            ("DROVER_SERVICE_HERDR_SETTING", self.herdr_setting.as_str()),
        ];
        Ok(match self.manager {
            Manager::Launchd => format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>{}</string>\n<key>Program</key><string>{}</string>\n<key>ProgramArguments</key><array>{}</array>\n<key>WorkingDirectory</key><string>{}</string>\n<key>EnvironmentVariables</key><dict>{}</dict>\n<key>RunAtLoad</key><true/>\n<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n<key>ThrottleInterval</key><integer>5</integer>\n<key>Umask</key><integer>63</integer>\n<key>StandardOutPath</key><string>{}</string>\n<key>StandardErrorPath</key><string>{}</string>\n</dict></plist>\n",
                xml(&self.label), xml(binary), args.iter().map(|v| format!("<string>{}</string>", xml(v))).collect::<String>(),
                xml(dir), environment.iter().map(|(key,value)|format!("<key>{}</key><string>{}</string>",xml(key),xml(value))).collect::<String>(), xml(text(&self.state_dir.join("service.stdout.log"))?), xml(text(&self.state_dir.join("service.stderr.log"))?)
            ),
            Manager::Systemd => format!(
                "[Unit]\nDescription=Drover hub ({})\nStartLimitIntervalSec=60\nStartLimitBurst=5\n\n[Service]\nType=exec\nExecStart={}\nWorkingDirectory={}\n{}UMask=0077\nRestart=on-failure\nRestartSec=5\nTimeoutStopSec=15\n\n[Install]\nWantedBy=default.target\n",
                self.label, args.iter().map(|v| unit_string(&v.replace('$',"$$"))).collect::<Vec<_>>().join(" "),
                unit_directory(dir), environment.iter().map(|(key,value)|format!("Environment={}\n",unit_string(&format!("{key}={value}")))).collect::<String>()
            ),
        })
    }
    fn validate(&self, dir: &Path) -> Result<()> {
        ensure!(
            self.version == 1 && self.uid == uid() && self.manager == Manager::current()?,
            "service installation belongs to another user/platform/version"
        );
        ensure!(
            self.state_dir == dir && self.label == label(dir),
            "service state identity does not match selected directory"
        );
        ensure!(
            self.generation.len() == 32 && self.generation.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid service installation generation"
        );
        let extension = if self.manager == Manager::Launchd {
            "plist"
        } else {
            "service"
        };
        ensure!(
            self.unit_path.is_absolute()
                && self.unit_path.file_name().and_then(|v| v.to_str())
                    == Some(&format!("{}.{}", self.label, extension)),
            "service unit identity changed"
        );
        ensure!(
            self.executable.is_absolute(),
            "service executable must be absolute"
        );
        bounded(&self.herdr_setting)?;
        if let Some(path) = &self.herdr_executable {
            ensure!(path.is_absolute(), "captured Herdr path must be absolute");
        }
        bounded(&self.path)?;
        ensure!(
            std::env::split_paths(&self.path).all(|dir| dir.is_absolute()),
            "captured service PATH contains a cwd-dependent entry"
        );
        ensure!(
            read_owned(&self.unit_path)? == self.render()?.as_bytes(),
            "native service file changed; refusing to manage an unverified unit"
        );
        Ok(())
    }
    fn target(&self) -> String {
        format!("gui/{}/{}", self.uid, self.label)
    }
    fn unit(&self) -> String {
        format!("{}.service", self.label)
    }
}
pub fn installation(layout: &Layout) -> Result<Option<Installation>> {
    let dir = &layout.state;
    let Some(bytes) = optional_owned(&manifest(dir))? else {
        return Ok(None);
    };
    let mut value: Installation = serde_json::from_slice(&bytes)?;
    value.state_dir_flag = layout.state_dir_flag();
    value.validate(dir)?;
    Ok(Some(value))
}

async fn command(program: &str, args: &[&str]) -> Result<std::process::Output> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    tokio::time::timeout(Duration::from_secs(5), command.output())
        .await
        .context("native user manager timed out")?
        .with_context(|| {
            format!(
                "cannot execute {program}; use a logged-in user session with its native manager"
            )
        })
}
async fn checked(program: &str, args: &[&str]) -> Result<()> {
    let result = command(program, args).await?;
    ensure!(result.status.success(), "native user manager rejected the operation; inspect service status and its native user-manager logs");
    Ok(())
}
fn property<'a>(output: &'a str, key: &str, separator: &str) -> Option<&'a str> {
    output
        .lines()
        .find_map(|line| line.trim().strip_prefix(key)?.strip_prefix(separator))
        .map(str::trim)
}
fn systemd_native(value: &Installation, output: &str) -> Result<Native> {
    if property(output, "LoadState", "=") == Some("not-found") {
        return Ok(Native {
            loaded: false,
            owned: false,
            pid: None,
            state: "stopped".into(),
            problem: None,
        });
    }
    ensure!(
        property(output, "LoadState", "=").is_some(),
        "systemd user manager is unavailable; log in with a working user bus"
    );
    let owned = property(output, "FragmentPath", "=") == value.unit_path.to_str()
        && property(output, "DropInPaths", "=") == Some("");
    let pid = property(output, "MainPID", "=")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|p| *p > 1);
    let load = property(output, "LoadState", "=");
    let problem = match load {
        Some("bad-setting" | "error" | "masked") => Some("Native systemd unit cannot load. Any reported PID is unverified and restart is refused. Verify its generated definition with systemd-analyze --user verify, then correct the installation before explicitly starting it."),
        Some("loaded") => None,
        _ => Some("Native systemd unit is not fully loaded. Any reported PID is unverified and restart is refused. Inspect its user-manager load state before starting it."),
    };
    let state = if problem.is_some() {
        if matches!(load, Some("bad-setting" | "error" | "masked")) {
            "failed"
        } else {
            "unavailable"
        }
    } else {
        match property(output, "ActiveState", "=") {
            Some("active") if pid.is_some() => "running",
            Some("activating") => "starting",
            Some("failed") => "failed",
            Some("inactive") => "stopped",
            _ => "unknown",
        }
    };
    Ok(Native {
        loaded: true,
        owned,
        pid,
        state: state.into(),
        problem,
    })
}
fn launchd_native(value: &Installation, output: &std::process::Output) -> Result<Native> {
    let text = std::str::from_utf8(&output.stdout)?;
    let pid = property(text, "pid", " = ")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|p| *p > 1);
    if !output.status.success() {
        // Measured exact-label failure proves both the selected GUI domain and
        // label absence. Generic errors must not trigger a global domain query.
        let missing = format!(
            "Bad request.\nCould not find service \"{}\" in domain for user gui: {}\n",
            value.label, value.uid
        );
        if value.uid == uid()
            && output.status.code() == Some(113)
            && output.stdout.is_empty()
            && output.stderr == missing.as_bytes()
        {
            return Ok(Native {
                loaded: false,
                owned: false,
                pid: None,
                state: "stopped".into(),
                problem: None,
            });
        }
        return Ok(Native {
            // Absence is unproven: conservatively retain possible presence so
            // start/stop/install cannot act on an unverified native job.
            loaded: true,
            owned: false,
            pid,
            state: "unavailable".into(),
            problem: Some("Native launchd query did not establish this label's state. Any reported PID is unverified and management is refused. Log in to the macOS desktop and inspect this exact LaunchAgent label with launchctl print before explicitly retrying."),
        });
    }
    let owned = value.uid == uid()
        && property(text, "path", " = ") == value.unit_path.to_str()
        && property(text, "program", " = ") == value.executable.to_str();
    Ok(Native {
        loaded: true,
        owned,
        pid,
        state: if pid.is_some() { "running" } else { "stopped" }.into(),
        problem: None,
    })
}

async fn native(value: &Installation) -> Result<Native> {
    match value.manager {
        Manager::Systemd => {
            let output = command("/usr/bin/systemctl", &["--user", "show", &value.unit(), "--no-pager", "--property=LoadState,ActiveState,SubState,MainPID,FragmentPath,DropInPaths,UnitFileState"]).await?;
            let output = std::str::from_utf8(&output.stdout)?;
            systemd_native(value, output)
        }
        Manager::Launchd => {
            let output = command("/bin/launchctl", &["print", &value.target()]).await?;
            launchd_native(value, &output)
        }
    }
}

async fn start(value: &Installation) -> Result<()> {
    let current = native(value).await?;
    ensure!(
        !current.loaded || current.owned,
        "{}", current.problem.unwrap_or("native unit ownership is unverified; inspect service status before starting or replacing it")
    );
    match value.manager {
        Manager::Launchd if !current.loaded => {
            checked(
                "/bin/launchctl",
                &[
                    "bootstrap",
                    &format!("gui/{}", value.uid),
                    text(&value.unit_path)?,
                ],
            )
            .await
        }
        Manager::Launchd if current.pid.is_none() => {
            checked("/bin/launchctl", &["kickstart", &value.target()]).await
        }
        Manager::Launchd => Ok(()),
        Manager::Systemd => {
            checked(
                "/usr/bin/systemctl",
                &["--user", "reset-failed", &value.unit()],
            )
            .await?;
            checked("/usr/bin/systemctl", &["--user", "start", &value.unit()]).await
        }
    }
}
async fn stop(value: &Installation) -> Result<()> {
    let current = native(value).await?;
    ensure!(
        !current.loaded || current.owned,
        "{}",
        current.problem.unwrap_or(
            "native unit ownership is unverified; inspect service status before stopping it"
        )
    );
    if !current.loaded {
        return Ok(());
    }
    match value.manager {
        // Unload, rather than stop: KeepAlive must not immediately respawn it.
        Manager::Launchd => checked("/bin/launchctl", &["bootout", &value.target()]).await,
        Manager::Systemd => checked("/usr/bin/systemctl", &["--user", "stop", &value.unit()]).await,
    }
}

pub async fn execute(layout: &Layout, action: Action) -> Result<Status> {
    let mut layout = layout.clone();
    layout.state = crate::startup::directory(&layout.state)?;
    let dir = layout.state.clone();
    let _operation = crate::startup::lock_operation(&dir).await?;
    let mut installed = installation(&layout)?;
    match action {
        Action::Install => {
            if installed.is_none() {
                let _hub = crate::startup::lock_hub(&dir)
                    .context("stop the unmanaged hub before installing its service")?;
                let raw_path =
                    std::env::var("PATH").context("PATH must be UTF-8 for service capture")?;
                let path = capture_path(&raw_path, &std::env::current_dir()?)?;
                let (herdr_setting, herdr_executable) = captured_herdr(&layout, &path)?;
                let manager = Manager::current()?;
                let label = label(&dir);
                let value = Installation {
                    version: 1,
                    generation: crate::random_hex(16),
                    uid: uid(),
                    manager,
                    unit_path: unit_path(manager, &label)?,
                    label,
                    state_dir: dir.clone(),
                    executable: std::fs::canonicalize(std::env::current_exe()?)?,
                    herdr_setting,
                    herdr_executable,
                    path,
                    state_dir_flag: layout.state_dir_flag(),
                };
                ensure!(!native(&value).await?.loaded,"the native manager already has this service label; inspect it before installing anything");
                let rendered = value.render()?;
                let parent = value
                    .unit_path
                    .parent()
                    .context("service unit has no parent")?;
                std::fs::create_dir_all(parent)?;
                // Never replace a pre-existing file just because its name matches.
                use std::io::Write;
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&value.unit_path)
                    .context("service unit already exists; inspect it before installation")?;
                if let Err(error) = (|| -> Result<()> {
                    file.write_all(rendered.as_bytes())?;
                    file.sync_all()?;
                    crate::sync_parent(&value.unit_path)
                })() {
                    let _ = std::fs::remove_file(&value.unit_path);
                    return Err(error);
                }
                if let Err(error) =
                    write_private(&manifest(&dir), &serde_json::to_vec_pretty(&value)?)
                {
                    let _ = std::fs::remove_file(&value.unit_path);
                    return Err(error);
                }
                for name in ["service.stdout.log", "service.stderr.log"] {
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .mode(0o600)
                        .custom_flags(libc::O_NOFOLLOW)
                        .open(dir.join(name))?;
                }
                installed = Some(value);
            }
            let value = installed.as_ref().unwrap();
            let owner = native(value).await?;
            ensure!(
                !owner.loaded || owner.owned,
                "{}", owner.problem.unwrap_or("native unit ownership is unverified; inspect service status before enabling this definition")
            );
            if value.manager == Manager::Systemd {
                checked("/usr/bin/systemctl", &["--user", "daemon-reload"]).await?;
                checked("/usr/bin/systemctl", &["--user", "enable", &value.unit()]).await?;
            }
        }
        Action::Start => {
            let value = installed.as_ref().context(
                "no service is installed; run drover service install for this state directory",
            )?;
            refuse_foreign_hub(value).await?;
            start(value).await?;
        }
        Action::Stop => stop(installed.as_ref().context("no service is installed")?).await?,
        Action::Uninstall => {
            let value = installed.as_ref().context("no service is installed")?;
            stop(value).await?;
            if value.manager == Manager::Systemd {
                checked("/usr/bin/systemctl", &["--user", "disable", &value.unit()]).await?;
            }
            let unsynced = remove_integration(value, &dir)?;
            if value.manager == Manager::Systemd {
                checked("/usr/bin/systemctl", &["--user", "daemon-reload"]).await?;
            }
            if let Some(error) = unsynced {
                return Err(error);
            }
        }
        Action::Status => {}
    }
    status(&layout, None).await
}

/// Removes the unit and the manifest. `Ok(Some(_))` means both removals
/// happened but a directory sync did not land.
fn remove_integration(value: &Installation, dir: &Path) -> Result<Option<anyhow::Error>> {
    // Recheck bytes immediately before removing only our integration.
    value.validate(dir)?;
    // A sync error after one removal must never skip the other: with the unit
    // gone and the manifest left, a retry could not validate and uninstall.
    std::fs::remove_file(&value.unit_path)?;
    let unit_sync = crate::sync_landed_parent(&value.unit_path);
    std::fs::remove_file(manifest(dir))?;
    let manifest_sync = crate::sync_landed_parent(&manifest(dir));
    Ok(unit_sync.err().or(manifest_sync.err()))
}

async fn refuse_foreign_hub(value: &Installation) -> Result<()> {
    if let Ok(lock) = crate::startup::lock_hub(&value.state_dir) {
        drop(lock);
        return Ok(());
    }
    let manager = native(value).await?;
    ensure!(
        manager.owned && manager.pid.is_some(),
        "selected state is held by a hub outside its installed service; stop it explicitly first"
    );
    let authenticated = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(mint) = crate::browser_login::mint_with_pid(&value.state_dir).await {
                let current = native(value).await?;
                ensure!(
                    current.owned && Some(mint.pid) == current.pid,
                    "the selected state hub is not the installed service process"
                );
                return Ok::<(), anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    authenticated.context("selected state is locked but its service ownership could not be authenticated; wait for startup or stop the unmanaged hub explicitly")?
}

/// Why `doctor --fix` must not refresh this state's service PATH (uninstall,
/// then install), or `None` when it may. It never changes the unit, but it is not
/// strictly read-only: taking the hub lock to test it can create the lock file.
pub async fn path_refresh_blocker(layout: &Layout) -> Option<String> {
    path_refresh_blocker_with(
        layout,
        |value| async move { refuse_foreign_hub(&value).await },
    )
    .await
}
async fn path_refresh_blocker_with<F, Fut>(layout: &Layout, owner: F) -> Option<String>
where
    F: FnOnce(Installation) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    // Never creates the directory: a typo'd or absent state has no service.
    let mut layout = layout.clone();
    layout.state = match std::fs::canonicalize(&layout.state) {
        Ok(dir) => dir,
        Err(error) => return Some(format!("state directory unavailable: {error}")),
    };
    let value = match installation(&layout) {
        Ok(Some(value)) => value,
        Ok(None) => return Some("no service is installed for this state directory".into()),
        Err(error) => return Some(format!("installation could not be verified: {error:#}")),
    };
    // A free hub lock means no hub at all; a held one must be the service's own.
    match crate::startup::lock_hub(&value.state_dir) {
        Ok(lock) => {
            drop(lock);
            None
        }
        Err(_) => owner(value).await.err().map(|error| format!("{error:#}")),
    }
}

/// Called while the selected-state open coordination lock is already held.
/// Some means service ownership applies: never fall back to an unmanaged hub.
pub async fn open_installed(layout: &Layout) -> Result<Option<String>> {
    let dir = &layout.state;
    let Some(value) = installation(layout)? else {
        return Ok(None);
    };
    refuse_foreign_hub(&value).await?;
    start(&value).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < deadline {
        if let Ok(mint) = crate::browser_login::mint_with_pid(dir).await {
            let owner = native(&value).await?;
            ensure!(
                owner.owned && owner.pid == Some(mint.pid),
                "authenticated hub is not owned by the selected native service"
            );
            return Ok(Some(mint.url));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("selected service did not expose authenticated login; run drover service status{} and inspect native user-manager logs. No unmanaged hub was started", layout.state_dir_args())
}

pub fn hub_installation(layout: &Layout, generation: Option<&str>) -> Result<Option<Installation>> {
    match (installation(layout)?,generation) {
        (None,None)=>Ok(None),
        (Some(value),Some(id)) if value.generation==id=>Ok(Some(value)),
        (Some(_),_)=>bail!("selected state belongs to an installed service; use drover service start or uninstall it before foreground use"),
        (None,Some(_))=>bail!("service installation is missing; refusing a stale managed launch"),
    }
}
pub fn generation(value: &Installation) -> &str {
    &value.generation
}
pub fn runtime_herdr(value: &Installation, configured: &str) -> String {
    let captured = (configured == value.herdr_setting)
        .then_some(value.herdr_executable.as_ref())
        .flatten();
    captured
        .cloned()
        .or_else(|| resolve(configured, &value.path))
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_else(|| configured.into())
}
pub fn captured_path(value: &Installation) -> &str {
    &value.path
}

/// The owner's saved settings. The service never writes them; the hub is
/// their sole writer.
fn open_settings(layout: &Layout) -> Result<crate::settings::Settings> {
    crate::settings::Settings::open_in(&layout.config, &layout.state, Default::default(), None)
}
/// The Herdr setting an install records, and what it resolves to on `path`.
fn captured_herdr(layout: &Layout, path: &str) -> Result<(String, Option<PathBuf>)> {
    let herdr_bin = open_settings(layout)?.effective().restart.herdr_bin;
    let resolved = resolve(&herdr_bin, path);
    Ok((herdr_bin, resolved))
}

pub async fn status(layout: &Layout, current_generation: Option<&str>) -> Result<Status> {
    let dir = &layout.state;
    let settings = open_settings(layout)?;
    let mut view = Status {
        installed: false,
        state: "not_installed".into(),
        manager: format!("{:?}", Manager::current()?).to_lowercase(),
        label: None,
        unit_path: None,
        state_dir: dir.into(),
        state_dir_flag: layout.state_dir_flag(),
        config_path: layout.config.join(crate::settings::CONFIG_TOML),
        executable: None,
        captured_path: None,
        captured_herdr: None,
        configured_herdr: None,
        pid: None,
        generation: None,
        process: None,
        process_epoch: None,
        can_restart: false,
        revision: settings.document.revision,
        warnings: Vec::new(),
        last_restart: None,
    };
    let Some(value) = installation(layout)? else {
        return Ok(view);
    };
    view.installed = true;
    view.label = Some(value.label.clone());
    view.unit_path = Some(value.unit_path.clone());
    view.executable = Some(value.executable.clone());
    view.captured_path = Some(value.path.clone());
    view.captured_herdr = value.herdr_executable.clone();
    view.generation = Some(value.generation.clone());
    let configured = settings.effective().restart.herdr_bin;
    let selected = runtime_herdr(&value, &configured);
    view.configured_herdr =
        if Path::new(&selected).is_absolute() && executable(Path::new(&selected)) {
            Some(PathBuf::from(selected))
        } else {
            None
        };
    if !executable(&value.executable) {
        view.warnings.push(
            "Installed Drover executable is missing; reinstall from an available binary.".into(),
        );
    }
    if view.configured_herdr.is_none() {
        view.warnings.push(format!("Herdr {} is unavailable in the captured service PATH. Set an absolute Herdr executable in Settings and restart, or reinstall to capture a new PATH. Drover never starts Herdr.",settings.effective().restart.herdr_bin));
    }
    for cli in ["claude", "codex", "opencode"] {
        if resolve(cli, &value.path).is_none() {
            view.warnings.push(format!("{cli} is missing from the captured service PATH; install it there or reinstall after updating PATH."));
        }
    }
    match native(&value).await {
        Ok(owner) => {
            let native_restartable = owner.can_restart_process(std::process::id());
            view.state = owner.state;
            view.pid = owner.pid;
            if let Some(problem) = owner.problem {
                view.warnings.push(problem.into());
            }
            if view.state == "failed" && owner.problem.is_none() {
                view.warnings.push("Native startup failed or reached its restart limit. Inspect the user-manager logs, correct the saved configuration/environment, then explicitly start the service.".into());
            }
            if owner.loaded && !owner.owned {
                view.warnings.push(
                    "Native unit ownership is unverified; management actions are refused.".into(),
                );
            }
            view.can_restart =
                native_restartable && current_generation == Some(value.generation.as_str());
            if view.can_restart {
                view.process = Some(crate::process_identity::ProcessIdentity::current()?);
                view.process_epoch = Some(fingerprint(&serde_json::to_vec(&view.process)?));
            }
        }
        Err(error) => {
            view.state = "unavailable".into();
            view.warnings.push(error.to_string());
        }
    }
    view.last_restart = receipts(dir)?
        .values()
        .max_by_key(|r| r.created_ms)
        .cloned();
    Ok(view)
}

/// Read one immutable restart receipt without admitting or repeating an action.
pub fn restart_receipt(dir: &Path, request_id: &str) -> Result<Option<RestartReceipt>> {
    ensure!(
        !request_id.is_empty()
            && request_id.len() <= 100
            && request_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "invalid restart request ID"
    );
    Ok(receipts(dir)?.get(request_id).cloned())
}

fn receipts(dir: &Path) -> Result<BTreeMap<String, RestartReceipt>> {
    let path = dir.join("service-restarts.json");
    match optional_owned(&path)? {
        Some(bytes) => Ok(serde_json::from_slice(&bytes)?),
        None => Ok(BTreeMap::new()),
    }
}
fn save_receipts(dir: &Path, values: &BTreeMap<String, RestartReceipt>) -> Result<()> {
    write_private(
        &dir.join("service-restarts.json"),
        &serde_json::to_vec(values)?,
    )
}
pub async fn request_restart(
    layout: &Layout,
    generation: &str,
    request: RestartRequest,
) -> Result<RestartReceipt> {
    let dir = &layout.state;
    let _operation = crate::startup::lock_operation(dir).await?;
    let mut values = receipts(dir)?;
    if let Some(existing) = values.get(&request.request_id) {
        ensure!(
            existing.request == request,
            "restart request ID was already used for a different intent"
        );
        return Ok(existing.clone());
    }
    ensure!(!values.values().any(|r| r.request.process == request.process && matches!(r.outcome.as_str(), "queued" | "attempted")), "a restart attempt is already recorded for this hub; inspect status or explicitly stop/start the service instead of repeating it");
    ensure!(
        !request.request_id.is_empty()
            && request.request_id.len() <= 100
            && request
                .request_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "invalid restart request ID"
    );
    ensure!(values.len()<10000,"service restart receipt capacity reached; inspect private service records before requesting more");
    validate_restart(layout, generation, &request).await?;
    let receipt=RestartReceipt {request:request.clone(),created_ms:crate::state::now_ms(),outcome:"queued".into(),detail:"Restart requested. Nothing will be automatically resent; reconnect with drover open for this state directory.".into()};
    values.insert(request.request_id.clone(), receipt.clone());
    save_receipts(dir, &values)?;
    let layout = layout.clone();
    let generation = generation.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = perform_restart(&layout, &generation, &request).await;
    });
    Ok(receipt)
}
async fn validate_restart(
    layout: &Layout,
    generation: &str,
    request: &RestartRequest,
) -> Result<Installation> {
    let value = installation(layout)?.context("no service is installed")?;
    ensure!(
        value.generation == generation && request.generation == generation,
        "service installation changed; reload status"
    );
    ensure!(
        request.process == crate::process_identity::ProcessIdentity::current()?,
        "hub process changed; reload status instead of repeating restart"
    );
    validate_restart_settings(layout, request.revision)?;
    let owner = native(&value).await?;
    ensure!(
        owner.can_restart_process(std::process::id()),
        "{}", owner.problem.unwrap_or("this hub is not verified as a running native service process; inspect service status before restarting")
    );
    Ok(value)
}
fn validate_restart_settings(layout: &Layout, revision: u64) -> Result<()> {
    let dir = &layout.state;
    let settings = open_settings(layout)?;
    ensure!(
        settings.document.revision == revision,
        "settings changed; reload before restarting"
    );
    ensure!(settings.effective().restart.state_dir.as_ref().is_none_or(|destination|destination==dir),"state directory changes require explicit migration/reinstall; restart never redirects state");
    Ok(())
}
async fn perform_restart(
    layout: &Layout,
    generation: &str,
    request: &RestartRequest,
) -> Result<()> {
    let dir = &layout.state;
    let _operation = crate::startup::lock_operation(dir).await?;
    let mut values = receipts(dir)?;
    let receipt = values
        .get_mut(&request.request_id)
        .context("restart intent missing")?;
    if receipt.outcome != "queued" {
        return Ok(());
    }
    let value = match validate_restart(layout, generation, request).await {
        Ok(value) => value,
        Err(error) => {
            receipt.outcome = "not_sent".into();
            receipt.detail = error.to_string();
            save_receipts(dir, &values)?;
            return Ok(());
        }
    };
    receipt.outcome = "attempted".into();
    receipt.detail="Native restart attempt recorded; delivery or confirmation may be lost as the hub exits. Reconnect with drover open. This request will not be resent.".into();
    save_receipts(dir, &values)?;
    match value.manager {
        Manager::Launchd => checked("/bin/launchctl", &["kickstart", "-k", &value.target()]).await,
        Manager::Systemd => {
            checked(
                "/usr/bin/systemctl",
                &["--user", "--no-block", "restart", &value.unit()],
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(dir: &Path) -> Layout {
        Layout::standalone(dir)
    }

    // Filesystem fixtures do not impersonate a native manager.
    fn fixture() -> (tempfile::TempDir, Installation) {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = std::fs::canonicalize(dir.path()).unwrap();
        let value = installed_at(&state_dir, Some(state_dir.clone()));
        (dir, value)
    }
    fn installed_at(state_dir: &Path, flag: Option<PathBuf>) -> Installation {
        let state_dir = state_dir.to_path_buf();
        let manager = Manager::current().unwrap();
        let label = label(&state_dir);
        let suffix = if manager == Manager::Launchd {
            "plist"
        } else {
            "service"
        };
        let value = Installation {
            version: 1,
            generation: "a".repeat(32),
            uid: uid(),
            manager,
            unit_path: state_dir.join(format!("{label}.{suffix}")),
            label,
            state_dir: state_dir.clone(),
            executable: std::env::current_exe().unwrap(),
            path: "/usr/bin:/bin".into(),
            herdr_setting: "herdr".into(),
            herdr_executable: None,
            state_dir_flag: flag,
        };
        std::fs::write(&value.unit_path, value.render().unwrap()).unwrap();
        write_private(
            &manifest(&value.state_dir),
            &serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
        value
    }

    /// An override root whose `config/config.toml` holds a non-default Herdr
    /// and session, with a service installed in its state tier.
    fn override_root_with_saved_settings() -> (tempfile::TempDir, Layout, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let layout = Layout::override_root(&root);
        std::fs::create_dir_all(&layout.config).unwrap();
        std::fs::create_dir_all(&layout.state).unwrap();
        std::fs::set_permissions(&layout.state, std::fs::Permissions::from_mode(0o700)).unwrap();
        let herdr = root.join("saved herdr");
        tool(&herdr);
        std::fs::write(
            layout.config.join(crate::settings::CONFIG_TOML),
            format!(
                "[restart]\nherdr_bin = {:?}\nherdr_session = \"saved\"\n",
                herdr.to_str().unwrap()
            ),
        )
        .unwrap();
        installed_at(&layout.state, layout.state_dir_flag());
        (dir, layout, herdr)
    }

    #[tokio::test]
    async fn status_reads_saved_settings_from_the_config_tier() {
        let (_dir, layout, herdr) = override_root_with_saved_settings();
        let view = status(&layout, None).await.unwrap();
        assert!(view.installed);
        assert_eq!(view.config_path, layout.config.join("config.toml"));
        assert_eq!(view.configured_herdr, Some(herdr));
    }

    #[test]
    fn install_captures_the_herdr_saved_in_the_config_tier() {
        let (_dir, layout, herdr) = override_root_with_saved_settings();
        let (setting, executable) = captured_herdr(&layout, "/usr/bin:/bin").unwrap();
        assert_eq!(setting, herdr.to_str().unwrap());
        assert_eq!(executable, Some(herdr));
    }

    // config.toml cannot hold `restart.state_dir` or a revision; only a legacy
    // config.json in the config tier can, so that is where these live.
    #[tokio::test]
    async fn revision_and_saved_state_directory_come_from_the_config_tier() {
        let (_dir, layout, _) = override_root_with_saved_settings();
        std::fs::remove_file(layout.config.join(crate::settings::CONFIG_TOML)).unwrap();
        let mut document = crate::settings::Document {
            revision: 7,
            ..Default::default()
        };
        document.config.restart.state_dir = Some(layout.state.join("destination"));
        write_private(
            &layout.config.join("config.json"),
            &serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();
        assert_eq!(status(&layout, None).await.unwrap().revision, 7);
        let stale = validate_restart_settings(&layout, 0).unwrap_err();
        assert!(stale.to_string().contains("settings changed"), "{stale}");
        let redirect = validate_restart_settings(&layout, 7).unwrap_err();
        assert!(
            redirect
                .to_string()
                .contains("state directory changes require"),
            "{redirect}"
        );
    }
    #[tokio::test]
    async fn path_refresh_blocker_covers_not_installed_free_lock_and_a_foreign_hub() {
        // Not installed.
        let empty = tempfile::tempdir().unwrap();
        let reason = path_refresh_blocker(&at(empty.path())).await.unwrap();
        assert!(reason.contains("no service is installed"), "{reason}");
        // Installed, no hub: may refresh. Owner is never consulted.
        let (dir, _value) = fixture();
        let never = |_| async { panic!("owner must not be asked when the lock is free") };
        assert_eq!(
            path_refresh_blocker_with(&at(dir.path()), never).await,
            None
        );
        // An unmanaged hub holds the lock: skip with the owner's reason.
        let _hub = crate::startup::lock_hub(dir.path()).unwrap();
        let foreign = |_| async {
            Err(anyhow::anyhow!(
                "held by a hub outside its installed service"
            ))
        };
        let reason = path_refresh_blocker_with(&at(dir.path()), foreign)
            .await
            .unwrap();
        assert!(reason.contains("outside its installed service"), "{reason}");
        // The service's own hub holds it: may refresh.
        assert_eq!(
            path_refresh_blocker_with(&at(dir.path()), |_| async { Ok(()) }).await,
            None
        );
    }
    #[tokio::test]
    async fn path_refresh_blocker_never_creates_a_missing_state_directory() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("typo");
        let reason = path_refresh_blocker(&at(&missing)).await.unwrap();
        assert!(reason.contains("unavailable"), "{reason}");
        assert!(!missing.exists());
    }
    #[tokio::test]
    async fn a_foreign_hub_blocker_stops_the_planned_refresh_even_with_yes() {
        use crate::doctor::{
            execute, plan_with, service_path_check, FixRunner, RefreshContext, RefreshProbe,
            RunResult,
        };
        struct Count(std::sync::Mutex<usize>);
        impl FixRunner for Count {
            fn run(
                &self,
                _: &str,
                _: &[String],
                _: Duration,
            ) -> impl std::future::Future<Output = RunResult> + Send {
                *self.0.lock().unwrap() += 1;
                std::future::ready(RunResult::Exited {
                    code: Some(0),
                    output: String::new(),
                })
            }
        }
        // The real blocker logic against a real held lock, with a foreign owner:
        // no native manager is queried.
        struct Foreign;
        impl RefreshProbe for Foreign {
            async fn blocker(&self, layout: &Layout) -> Option<String> {
                path_refresh_blocker_with(layout, |_| async {
                    Err(anyhow::anyhow!(
                        "held by a hub outside its installed service"
                    ))
                })
                .await
            }
            async fn installed(&self, _: &Layout) -> bool {
                true
            }
        }
        let (dir, _value) = fixture();
        let _hub = crate::startup::lock_hub(dir.path()).unwrap();
        let context = RefreshContext {
            layout: at(dir.path()),
            drover: "drover".into(),
        };
        let bin = tempfile::tempdir().unwrap();
        tool(&bin.path().join("claude"));
        let mut warn =
            service_path_check("claude", "", &bin.path().to_string_lossy(), &at(dir.path()));
        warn.host = "local".into();
        let fixes = plan_with(&[warn], "herdr", None, Some(&context));
        assert_eq!(fixes.len(), 1);
        let runner = Count(Default::default());
        let mut err = Vec::new();
        let done = execute(&fixes, true, false, &runner, &Foreign, &mut err).await;
        let err = String::from_utf8(err).unwrap();
        assert!(!done.ran && *runner.0.lock().unwrap() == 0, "{err}");
        assert!(err.contains("skipped, held by a hub outside"), "{err}");
    }
    fn tool(path: &Path) {
        std::fs::write(path, "#!/bin/sh\nprintf '%s' '{\"panes\":[]}'\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn definitions_capture_environment_without_settings_overrides() {
        let (_dir, mut value) = fixture();
        value.path = "/tools/$literal:/percent%/bin".into();
        value.herdr_executable = Some(PathBuf::from("/tools/herdr & retained"));
        value.manager = Manager::Launchd;
        let plist = value.render().unwrap();
        assert!(plist.contains("<key>SuccessfulExit</key><false/>"));
        assert!(plist.contains("<key>RunAtLoad</key><true/>"));
        assert!(plist.contains("<key>ThrottleInterval</key><integer>5</integer>"));
        assert!(plist.contains("/tools/herdr &amp; retained"));
        value.manager = Manager::Systemd;
        let unit = value.render().unwrap();
        assert!(unit.contains("Restart=on-failure\nRestartSec=5"));
        assert!(unit.contains("WantedBy=default.target"));
        assert!(unit.contains("Environment=\"PATH=/tools/$literal:/percent%%/bin\""));
        for text in [plist, unit] {
            assert!(text.contains("--state-dir"));
            assert!(text.contains("--service-generation"));
            for flag in [
                "--listen",
                "--herdr-bin",
                "--herdr-session",
                "--ssh-bin",
                "--remote-drover",
            ] {
                assert!(
                    !text.contains(flag),
                    "stored/default setting became a flag override"
                );
            }
        }
    }

    fn launchd_output(code: i32, stdout: &str, stderr: &str) -> std::process::Output {
        use std::os::unix::process::ExitStatusExt;
        std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[test]
    fn launchd_query_failures_do_not_establish_absence() {
        let (_dir, mut value) = fixture();
        value.manager = Manager::Launchd;
        // Recorded launchctl shape from the exact-label preflight, with the
        // fixture's current UID/label substituted; no native command is run.
        let missing = format!(
            "Bad request.\nCould not find service \"{}\" in domain for user gui: {}\n",
            value.label, value.uid
        );
        let absent = launchd_native(&value, &launchd_output(113, "", &missing)).unwrap();
        assert!(!absent.loaded && !absent.owned && absent.pid.is_none());
        assert_eq!(absent.state, "stopped");
        assert!(absent.problem.is_none());
        for (case, code, stdout, stderr) in [
            (
                "missing domain",
                113,
                "",
                format!("Could not find domain for user gui: {}\n", value.uid),
            ),
            ("generic failure", 113, "", "Bad request.\n".into()),
            (
                "wrong label",
                113,
                "",
                missing.replace(&value.label, "org.drover.hub.other"),
            ),
            (
                "wrong UID",
                113,
                "",
                missing.replace(
                    &format!("gui: {}", value.uid),
                    &format!("gui: {}", value.uid + 1),
                ),
            ),
            ("wrong exit", 1, "", missing.clone()),
            (
                "contradictory stdout",
                113,
                "pid = 12345\n",
                missing.clone(),
            ),
            (
                "unexpected stderr",
                113,
                "",
                format!("{missing}additional failure\n"),
            ),
        ] {
            let result = launchd_native(&value, &launchd_output(code, stdout, &stderr)).unwrap();
            assert_eq!(result.state, "unavailable", "{case}");
            assert!(
                result.loaded && !result.owned,
                "{case}: unknown presence must refuse management"
            );
            assert!(result.problem.unwrap().contains("unverified"));
            assert_eq!(
                result.pid,
                (case == "contradictory stdout").then_some(12345)
            );
        }
        value.uid += 1;
        let foreign = format!(
            "Bad request.\nCould not find service \"{}\" in domain for user gui: {}\n",
            value.label, value.uid
        );
        let result = launchd_native(&value, &launchd_output(113, "", &foreign)).unwrap();
        assert_eq!(
            result.state, "unavailable",
            "stored foreign UID cannot establish current GUI absence"
        );
        assert!(result.loaded && !result.owned && result.problem.is_some());
    }

    #[test]
    fn launchd_loaded_job_keeps_definition_ownership_and_pid_checks() {
        let (_dir, mut value) = fixture();
        value.manager = Manager::Launchd;
        let observed = format!(
            "path = {}\nprogram = {}\npid = 12345\n",
            value.unit_path.display(),
            value.executable.display()
        );
        let result = launchd_native(&value, &launchd_output(0, &observed, "")).unwrap();
        assert!(result.loaded && result.owned && result.problem.is_none());
        assert_eq!(result.pid, Some(12345));
        assert_eq!(result.state, "running");
        assert!(result.can_restart_process(12345));
        let changed = observed.replace(value.unit_path.to_str().unwrap(), "/unrelated/job.plist");
        let result = launchd_native(&value, &launchd_output(0, &changed, "")).unwrap();
        assert!(result.loaded && !result.owned);
        assert!(!result.can_restart_process(12345));
        assert_eq!(result.pid, Some(12345));
        let stopped = observed.replace("pid = 12345", "pid = 0");
        let result = launchd_native(&value, &launchd_output(0, &stopped, "")).unwrap();
        assert!(result.loaded && result.owned && result.pid.is_none());
        assert_eq!(result.state, "stopped");
        assert!(!result.can_restart_process(12345));
    }

    #[test]
    fn restart_requires_running_problem_free_owned_current_process() {
        let (_dir, mut value) = fixture();
        value.manager = Manager::Systemd;
        let pid = std::process::id();
        let observed = format!(
            "MainPID={pid}\nLoadState=loaded\nActiveState=active\nFragmentPath={}\nDropInPaths=\n",
            value.unit_path.display()
        );
        let healthy = systemd_native(&value, &observed).unwrap();
        assert!(healthy.can_restart_process(pid));
        // Admission checks this before writing intent; queued execution
        // rechecks it before recording an attempted native action.
        for load in ["bad-setting", "error", "masked", "stub"] {
            let owner = systemd_native(
                &value,
                &observed.replace("LoadState=loaded", &format!("LoadState={load}")),
            )
            .unwrap();
            assert!(owner.owned && owner.loaded);
            assert_eq!(owner.pid, Some(pid), "retain the reported current PID");
            assert!(
                !owner.can_restart_process(pid),
                "unhealthy load {load} must refuse restart"
            );
        }
        for state in ["inactive", "activating", "failed", "unknown"] {
            let owner = systemd_native(
                &value,
                &observed.replace("ActiveState=active", &format!("ActiveState={state}")),
            )
            .unwrap();
            assert!(owner.owned && owner.loaded && owner.problem.is_none());
            assert_eq!(owner.pid, Some(pid));
            assert!(
                !owner.can_restart_process(pid),
                "non-running state {state} must refuse restart"
            );
        }
        let mut owner = systemd_native(&value, &observed).unwrap();
        owner.problem = Some("Native reply is unverified");
        assert_eq!(owner.state, "running");
        assert!(!owner.can_restart_process(pid));
        owner.problem = None;
        owner.owned = false;
        assert!(!owner.can_restart_process(pid));
        owner.owned = true;
        owner.loaded = false;
        assert!(!owner.can_restart_process(pid));
        owner.loaded = true;
        assert!(!owner.can_restart_process(pid + 1));
        assert!(owner.can_restart_process(pid));
    }

    #[test]
    fn systemd_load_failure_is_not_projected_as_stopped_or_restartable() {
        let (_dir, mut value) = fixture();
        value.unit_path = "/home/dv11test/.config/systemd/user/org.drover.hub.3ab2e263d47b668e42310ca7adea3396.service".into();
        // Recorded native systemd255 response from the failed first start.
        let observed = "MainPID=0\nLoadState=bad-setting\nActiveState=inactive\nSubState=dead\nFragmentPath=/home/dv11test/.config/systemd/user/org.drover.hub.3ab2e263d47b668e42310ca7adea3396.service\nDropInPaths=\nUnitFileState=enabled\n";
        let result = systemd_native(&value, observed).unwrap();
        assert_eq!(result.state, "failed");
        assert!(result.loaded && result.owned);
        assert!(result.pid.is_none());
        assert!(result
            .problem
            .unwrap()
            .contains("systemd-analyze --user verify"));
        let contradictory =
            systemd_native(&value, &observed.replace("MainPID=0", "MainPID=12345")).unwrap();
        assert_eq!(contradictory.state, "failed");
        assert_eq!(contradictory.pid, Some(12345));
        assert!(contradictory.problem.unwrap().contains("PID is unverified"));
        let changed = observed.replace("DropInPaths=", "DropInPaths=/unrelated/override.conf");
        assert!(!systemd_native(&value, &changed).unwrap().owned);
        for state in ["error", "masked", "stub"] {
            let result = systemd_native(&value, &observed.replace("bad-setting", state)).unwrap();
            assert_ne!(result.state, "stopped");
            assert!(result.problem.is_some() && result.pid.is_none());
        }
    }

    #[test]
    #[ignore = "coordinated non-root systemd255 parser gate; no manager/service operation"]
    fn systemd_parser_preserves_rendered_working_directory_paths() {
        assert_eq!(
            std::env::consts::OS,
            "linux",
            "requires the Linux parser gate"
        );
        assert_ne!(uid(), 0, "real parser permission gate must run non-root");
        let (dir, mut value) = fixture();
        value.manager = Manager::Systemd;
        value.executable = "/usr/bin/true".into();
        for (index, name) in [
            "plain",
            "space name",
            "quote\"'name",
            r"back\slash",
            "percent%and$dollar",
            "trailing space ",
            r"trailing-backslash\",
            "Unicode-λ-%-$-\"-\\ ",
        ]
        .iter()
        .enumerate()
        {
            let path = dir.path().join(name);
            std::fs::create_dir(&path).unwrap();
            value.state_dir = std::fs::canonicalize(path).unwrap();
            value.label = label(&value.state_dir);
            let unit = dir.path().join(format!("case-{index}.service"));
            write_private(&unit, value.render().unwrap().as_bytes()).unwrap();
            let output = std::process::Command::new("/usr/bin/systemd-analyze")
                .args(["--user", "--man=no", "--generators=no", "verify"])
                .arg(&unit)
                .env("XDG_RUNTIME_DIR", dir.path())
                .env("SYSTEMD_LOG_LEVEL", "debug")
                .output()
                .unwrap();
            let errors = String::from_utf8_lossy(&output.stderr)
                .lines()
                .filter(|line| line.contains("WorkingDirectory") || line.contains("bad unit file"))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(output.status.success(), "case {index}: {errors}");
            let stdout = String::from_utf8(output.stdout).unwrap();
            let parsed: Vec<_> = stdout
                .lines()
                .filter_map(|line| {
                    line.trim_start_matches(['\t', ' '])
                        .strip_prefix("WorkingDirectory: ")
                })
                .collect();
            // Keep trailing whitespace: successful parsing with the wrong cwd
            // would still break real login startup and relative operations.
            assert_eq!(
                parsed,
                vec![value.state_dir.to_str().unwrap()],
                "case {index}"
            );
        }
    }

    #[test]
    fn saved_restart_values_remain_editable_and_state_never_redirects() {
        let (_dir, value) = fixture();
        let before = std::fs::read(&value.unit_path).unwrap();
        let binary = value.state_dir.join("new herdr");
        tool(&binary);
        let mut settings = crate::settings::Settings::open(
            &value.state_dir,
            crate::settings::Overrides {
                state_dir: true,
                ..Default::default()
            },
        )
        .unwrap();
        let mut config = settings.document.config.clone();
        config.restart.listen = "127.0.0.1:49876".parse().unwrap();
        config.restart.herdr_bin = binary.to_string_lossy().into_owned();
        config.restart.herdr_session = "later".into();
        config.restart.ssh_bin = "different-ssh".into();
        settings.save(0, config).unwrap();
        assert!(settings.view().pending_restart);
        assert!(!settings.view().overrides.contains_key("herdr_bin"));
        assert!(!settings.view().overrides.contains_key("listen"));
        let reopened =
            crate::settings::Settings::open(&value.state_dir, Default::default()).unwrap();
        assert_eq!(reopened.effective().restart.herdr_session, "later");
        assert_eq!(
            runtime_herdr(&value, &reopened.effective().restart.herdr_bin),
            binary.to_string_lossy()
        );
        assert_eq!(std::fs::read(&value.unit_path).unwrap(), before);
        assert!(hub_installation(&at(&value.state_dir), None).is_err());
        assert_eq!(
            hub_installation(&at(&value.state_dir), Some(&value.generation))
                .unwrap()
                .unwrap()
                .state_dir,
            value.state_dir
        );
        let mut document = reopened.document;
        document.config.restart.state_dir = Some(value.state_dir.join("destination"));
        write_private(
            &value.state_dir.join("config.json"),
            &serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();
        assert!(validate_restart_settings(&at(&value.state_dir), document.revision).is_err());
        assert_eq!(
            installation(&at(&value.state_dir))
                .unwrap()
                .unwrap()
                .state_dir,
            value.state_dir
        );
        assert!(!value.state_dir.join("destination").exists());
    }

    #[test]
    fn changed_unit_and_symlink_records_refuse_without_touching_data() {
        let (_dir, value) = fixture();
        let state = value.state_dir.join("state.json");
        std::fs::write(&state, b"durable data").unwrap();
        std::fs::write(&value.unit_path, b"unrelated replacement").unwrap();
        assert!(installation(&at(&value.state_dir)).is_err());
        assert_eq!(
            std::fs::read(&value.unit_path).unwrap(),
            b"unrelated replacement"
        );
        std::fs::remove_file(manifest(&value.state_dir)).unwrap();
        std::os::unix::fs::symlink(&state, manifest(&value.state_dir)).unwrap();
        assert!(installation(&at(&value.state_dir)).is_err());
        assert!(write_private(&manifest(&value.state_dir), b"overwrite").is_err());
        assert_eq!(std::fs::read(&state).unwrap(), b"durable data");
    }

    #[tokio::test]
    async fn restart_retry_returns_receipt_without_native_action_or_changed_intent() {
        let (_dir, value) = fixture();
        let request = RestartRequest {
            request_id: "same-request".into(),
            generation: value.generation.clone(),
            revision: 0,
            process: crate::process_identity::ProcessIdentity::current().unwrap(),
        };
        let receipt = RestartReceipt {
            request: request.clone(),
            created_ms: 1,
            outcome: "attempted".into(),
            detail: "Delivery unknown; never repeat".into(),
        };
        save_receipts(
            &value.state_dir,
            &BTreeMap::from([(request.request_id.clone(), receipt)]),
        )
        .unwrap();
        let path = value.state_dir.join("service-restarts.json");
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            restart_receipt(&value.state_dir, "same-request")
                .unwrap()
                .unwrap()
                .request,
            request
        );
        assert!(restart_receipt(&value.state_dir, "missing-request")
            .unwrap()
            .is_none());
        assert!(restart_receipt(&value.state_dir, "invalid/request").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            request_restart(&at(&value.state_dir), &value.generation, request.clone())
                .await
                .unwrap()
                .outcome,
            "attempted"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let mut changed = request;
        changed.revision = 1;
        assert!(
            request_restart(&at(&value.state_dir), &value.generation, changed)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[tokio::test]
    async fn herdr_lookup_uses_captured_path_without_mutating_global_environment() {
        let dir = tempfile::tempdir().unwrap();
        let name = format!("fixture-herdr-{}", crate::random_hex(8));
        tool(&dir.path().join(&name));
        let client = crate::herdr::HerdrClient::new(&name, "isolated")
            .with_path(dir.path().to_string_lossy().into_owned());
        assert!(client.panes().await.unwrap().is_empty());
        assert!(crate::herdr::HerdrClient::new(&name, "isolated")
            .panes()
            .await
            .is_err());
    }

    #[test]
    fn a_standalone_directory_named_state_replays_as_itself_in_the_unit() {
        let (dir, mut value) = fixture();
        let named = value.state_dir.join("state");
        std::fs::create_dir(&named).unwrap();
        value.state_dir_flag = Layout::standalone(&named).state_dir_flag();
        let unit = value.render().unwrap();
        let named = named.to_str().unwrap();
        // launchd and systemd spell the argument pair differently.
        assert!(
            unit.contains(&format!(
                "<string>--state-dir</string><string>{named}</string>"
            )) || unit.contains(&format!("\"--state-dir\" \"{named}\"")),
            "{unit}"
        );
        drop(dir);
    }

    #[tokio::test]
    async fn status_shows_the_config_tiers_config_toml() {
        let root = tempfile::tempdir().unwrap();
        let layout = Layout::override_root(root.path());
        std::fs::create_dir_all(&layout.state).unwrap();
        let view = status(&layout, None).await.unwrap();
        assert_eq!(view.config_path, layout.config.join("config.toml"));
    }

    #[test]
    fn relative_path_entries_are_frozen_against_installation_cwd() {
        let captured = capture_path("/usr/bin:tools::.", Path::new("/owned/install")).unwrap();
        assert_eq!(
            std::env::split_paths(&captured).collect::<Vec<_>>(),
            vec![
                PathBuf::from("/usr/bin"),
                PathBuf::from("/owned/install/tools"),
                PathBuf::from("/owned/install"),
                PathBuf::from("/owned/install")
            ]
        );
    }
}

#[cfg(test)]
mod durability_tests {
    use super::*;
    #[test]
    fn a_real_directory_sync_error_restores_the_previous_service_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.json");
        write_private(&path, b"old").unwrap();
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            assert!(write_private(&path, b"new").is_err());
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        {
            let _fault = crate::DirectorySyncFault::inject(libc::ENOTSUP);
            write_private(&path, b"new").unwrap();
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn a_sync_error_after_the_unit_removal_still_removes_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = std::fs::canonicalize(dir.path()).unwrap();
        let manager = Manager::current().unwrap();
        let label = label(&state_dir);
        let suffix = if manager == Manager::Launchd {
            "plist"
        } else {
            "service"
        };
        let value = Installation {
            version: 1,
            generation: "a".repeat(32),
            uid: uid(),
            manager,
            unit_path: state_dir.join(format!("{label}.{suffix}")),
            label,
            state_dir: state_dir.clone(),
            executable: std::env::current_exe().unwrap(),
            path: "/usr/bin:/bin".into(),
            herdr_setting: "herdr".into(),
            herdr_executable: None,
            state_dir_flag: Some(state_dir.clone()),
        };
        std::fs::write(&value.unit_path, value.render().unwrap()).unwrap();
        write_private(&manifest(&state_dir), &serde_json::to_vec(&value).unwrap()).unwrap();
        let outcome = {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            remove_integration(&value, &state_dir)
        };
        assert!(!value.unit_path.exists(), "unit removed");
        assert!(
            !manifest(&state_dir).exists(),
            "a sync error must not strand the manifest"
        );
        let error = outcome
            .unwrap()
            .expect("the unlanded durability is reported");
        assert!(error.downcast_ref::<crate::ChangeLanded>().is_some());
        assert!(
            installation(&Layout::standalone(&state_dir))
                .unwrap()
                .is_none(),
            "retry sees no service"
        );
    }

    #[test]
    fn a_failed_first_write_removes_the_record_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.json");
        let error = {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            write_private(&path, b"new").unwrap_err()
        };
        assert!(
            format!("{error:#}").contains("restoring service record after directory sync failure"),
            "{error:#}"
        );
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_restored_record_is_private_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.json");
        write_private(&path, b"old").unwrap();
        let error = {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            write_private(&path, b"new").unwrap_err()
        };
        assert!(
            format!("{error:#}").contains("restoring service record after directory sync failure"),
            "{error:#}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_clean_restore_returns_the_original_sync_error_and_the_old_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.json");
        write_private(&path, b"old").unwrap();
        let error = {
            let _fault = crate::DirectorySyncFault::inject_first(libc::EIO);
            write_private(&path, b"new").unwrap_err()
        };
        let message = format!("{error:#}");
        assert!(message.contains("Input/output error"), "{message}");
        assert!(!message.contains("restoring service record"), "{message}");
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_clean_first_write_restore_returns_the_original_error_and_removes_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.json");
        let error = {
            let _fault = crate::DirectorySyncFault::inject_first(libc::EIO);
            write_private(&path, b"new").unwrap_err()
        };
        let message = format!("{error:#}");
        assert!(message.contains("Input/output error"), "{message}");
        assert!(!message.contains("restoring service record"), "{message}");
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
