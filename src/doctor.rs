//! Read-only, bounded setup checks. No agents, sessions or SSH trust are created.
//! Checks never run a fix or a `Check::remedy`. The only fixes will be the explicit
//! `drover doctor --fix`, specified by ADR 0004 (docs/adr/0004-doctor-may-run-fixes-only-under-explicit-fix.md),
//! which runs from a hard-coded table, never from `remedy`; plain `drover doctor`,
//! `GET /api/diagnostics` and Settings stay read-only. ADR 0008
//! (docs/adr/0008-doctor-migrates-the-legacy-layout.md) adds one narrow exception: with
//! `--fix --yes`, doctor migrates a legacy one-directory layout, creating the tier
//! directories and writing owner data. ADR 0012 adds the standing MCP entry: `--fix`
//! runs `claude mcp add` and allows its tools in Claude Code's settings.
use crate::cli_auth::quote as shell_quote;
use crate::{
    daemon,
    herdr::HerdrClient,
    host::{Link, RemoteConfig},
};
use clap::Args;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

mod standing;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

#[derive(Args, Clone)]
pub struct Options {
    #[arg(long, default_value = "herdr")]
    pub herdr_bin: String,
    #[arg(long, default_value = "default")]
    pub herdr_session: String,
    /// Required agent executable(s); default checks all three. Repeat as needed.
    #[arg(long, value_parser=["claude", "codex", "opencode"])]
    pub cli: Vec<String>,
    /// Absolute project checkout(s) to check, without reading their contents.
    #[arg(long)]
    pub checkout: Vec<PathBuf>,
    /// Running hub socket used by local run-scoped MCP.
    #[arg(long)]
    pub socket: Option<PathBuf>,
    /// Existing local run to check against the hub; requires --socket.
    #[arg(long, requires = "socket")]
    pub run: Option<String>,
    /// Check a remote SSH relay and spoke handshake, without binding its ID.
    #[arg(long)]
    pub host: Option<String>,
    #[arg(long, default_value = "ssh")]
    pub ssh_bin: String,
    #[arg(long, default_value = "drover")]
    pub remote_drover: String,
    #[arg(long)]
    pub spoke_socket: Option<String>,
    /// Inspect an installed service environment without starting or changing it.
    #[arg(long)]
    pub state_dir: Option<PathBuf>,
    /// Run the fixes from doctor's fixed table (ADR 0004), then re-check.
    #[arg(long)]
    pub fix: bool,
    /// With --fix, also allow the fixes that need confirmation.
    #[arg(long, requires = "fix")]
    pub yes: bool,
    /// With --fix, print what would run without running it.
    #[arg(long, requires = "fix")]
    pub dry_run: bool,
}
/// The diagnostic outcome is authoritative. `ok` is a conservative legacy
/// projection retained for existing JSON-array consumers: only Pass is true.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Pass,
    Fail,
    Warn,
    UnableToDetermine,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Check {
    pub check: String,
    pub outcome: Outcome,
    pub ok: bool,
    pub detail: String,
    /// Executable shell command only; explanatory prose belongs in guidance.
    /// Displayed for the owner to run; never executed by doctor, including
    /// under `--fix` (ADR 0004), which uses its own fixed table instead.
    pub remedy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
    pub host: String,
    pub target: Option<crate::herdr::HerdrTarget>,
    pub context: String,
    pub method: String,
    pub observed_ms: u64,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Totals {
    pub pass: usize,
    pub fail: usize,
    pub warn: usize,
    pub unable_to_determine: usize,
}
impl Totals {
    pub fn of(checks: &[Check]) -> Self {
        let mut totals = Self::default();
        for c in checks {
            match c.outcome {
                Outcome::Pass => totals.pass += 1,
                Outcome::Fail => totals.fail += 1,
                Outcome::Warn => totals.warn += 1,
                Outcome::UnableToDetermine => totals.unable_to_determine += 1,
            }
        }
        totals
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub checks: Vec<Check>,
    pub totals: Totals,
    pub observed_ms: u64,
}
impl Report {
    pub fn new(mut checks: Vec<Check>) -> Self {
        if checks.len() > 64 {
            let host = checks[0].host.clone();
            let target = checks[0].target.clone();
            checks.truncate(63);
            let mut omitted=result("diagnostic limit",Outcome::UnableToDetermine,"More than 64 checks were requested; remaining observations were not included. Narrow the explicit CLI scope.","Bounded report construction",None);
            omitted.host = host;
            omitted.target = target;
            checks.push(omitted);
        }
        for check in &mut checks {
            check.ok = check.outcome == Outcome::Pass;
            check.check = bounded_text(&check.check, 300);
            check.detail = redact(&check.detail, 1200);
            check.method = bounded_text(&check.method, 300);
            check.context = bounded_text(&check.context, 200);
            check.host = bounded_text(&check.host, 200);
            // A command is executable code: clipping or stripping characters
            // can change its meaning or leave quotes unbalanced. Omit it whole.
            if check
                .remedy
                .as_ref()
                .is_some_and(|r| r.chars().count() > 600 || r.chars().any(char::is_control))
            {
                check.remedy = None;
                check.guidance = Some(format!("Command omitted: it exceeds the 600-character display limit or contains control characters. Use the exact configured executable and host; no shortened command is safe to copy. {}", check.guidance.as_deref().unwrap_or_default()));
            }
            check.guidance = check.guidance.as_ref().map(|g| redact(g, 1200));
        }
        let observed_ms = checks
            .iter()
            .map(|c| c.observed_ms)
            .max()
            .unwrap_or_else(crate::state::now_ms);
        Self {
            totals: Totals::of(&checks),
            checks,
            observed_ms,
        }
    }
}
fn bounded_text(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}
/// Drop an entire sensitive line rather than risking a partial token. Raw
/// command output is never a remedy, and terminal controls never reach the UI.
fn redact(value: &str, limit: usize) -> String {
    let mut out = String::new();
    for line in value.lines() {
        let lower = line.to_ascii_lowercase();
        let sensitive = [
            "token",
            "password",
            "secret",
            "authorization",
            "bearer ",
            "api_key",
            "api-key",
            "private key",
            "cookie",
            "sk-",
            "ghp_",
            "github_pat_",
        ]
        .iter()
        .any(|key| lower.contains(key));
        if !out.is_empty() {
            out.push(' ');
        }
        if sensitive {
            out.push_str("[sensitive output redacted]");
        } else {
            out.extend(line.chars().filter(|c| !c.is_control()));
        }
        if out.chars().count() > limit {
            break;
        }
    }
    out.chars().take(limit).collect()
}
pub(crate) fn result(
    name: impl Into<String>,
    outcome: Outcome,
    detail: impl Into<String>,
    method: impl Into<String>,
    remedy: Option<String>,
) -> Check {
    Check {
        check: name.into(),
        ok: outcome == Outcome::Pass,
        outcome,
        detail: redact(&detail.into(), 1200),
        remedy,
        guidance: None,
        host: "local".into(),
        target: None,
        context: "execution host".into(),
        method: method.into(),
        observed_ms: crate::state::now_ms(),
    }
}
fn check(name: impl Into<String>, ok: bool, detail: impl Into<String>) -> Check {
    let name = name.into();
    let detail = detail.into();
    let outcome = if ok {
        Outcome::Pass
    } else if matches!(
        name.as_str(),
        "MCP hub socket"
            | "MCP run scope"
            | "MCP run report evidence"
            | "run target verification"
            | "SSH spoke connection"
    ) {
        Outcome::UnableToDetermine
    } else {
        Outcome::Fail
    };
    let method = match name.as_str() {
        "MCP hub socket" => "Read-only hub Overview request",
        "MCP stdio protocol" => "MCP initialize and tools/list only",
        "MCP run scope"
        | "MCP run report evidence"
        | "run target verification"
        | "run Herdr target" => "Read-only RunSummaryV1; no agent tool invoked",
        "SSH spoke connection" | "remote herdr target" => {
            "Strict-host-key SSH relay and spoke Hello; no saved binding"
        }
        _ if name.starts_with("hub Herdr target") => "Read-only Hosts request",
        _ => "Read-only diagnostic observation",
    };
    result(name, outcome, detail, method, None)
}
/// Bind returned host observations to the caller's exact stored route, never
/// to a browser-supplied target. Command remedies use validated SSH aliases.
pub fn bind(
    mut checks: Vec<Check>,
    host: &str,
    target: Option<&crate::herdr::HerdrTarget>,
    ssh_target: Option<&str>,
) -> Vec<Check> {
    for check in &mut checks {
        check.host = host.into();
        if check.target.is_none() {
            check.target = target.cloned();
        }
        if let (Some(remote), Some(remedy)) = (ssh_target, check.remedy.as_ref()) {
            check.remedy = Some(ssh_command(remote, remedy));
        }
    }
    checks
}
fn ssh_command(remote: &str, command: &str) -> String {
    format!("ssh {} {}", shell_quote(remote), shell_quote(command))
}
pub(crate) fn remote_version_remedy(remote: &str, program: &str) -> String {
    ssh_command(remote, &format!("{} --version", shell_quote(program)))
}
fn stored_target_check(name: impl Into<String>, value: Option<&serde_json::Value>) -> Check {
    let mut observed = match value
        .and_then(|v| serde_json::from_value::<crate::herdr::HerdrTarget>(v.clone()).ok())
    {
        Some(target) => {
            let status = target.ensure_supported();
            let detail=format!("Stored target: {}. {}",serde_json::to_string(&target).unwrap(),status.as_ref().map(|_|"Supported backend and nonempty session; live endpoint matching is checked separately".to_string()).unwrap_or_else(|e|format!("{e:#}")));
            let mut observed = check(name, status.is_ok(), detail);
            observed.target = Some(target);
            observed
        }
        None => result(
            name,
            Outcome::UnableToDetermine,
            "Stored target unavailable or unverified; no standalone probe target was substituted",
            "Read-only stored target metadata",
            None,
        ),
    };
    observed.context = "stored target identity; separate from standalone probe".into();
    observed
}

#[derive(Debug)]
enum Inconclusive {
    Timeout,
    OutputLimit,
    InvalidOutput,
}
impl std::fmt::Display for Inconclusive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Timeout => "dependency command timed out",
            Self::OutputLimit => "dependency output exceeds diagnostic limit",
            Self::InvalidOutput => "dependency output is empty or unparseable",
        })
    }
}
impl std::error::Error for Inconclusive {}
fn probe_failure(name: &str, error: anyhow::Error, method: &str, remedy: Option<String>) -> Check {
    let outcome = if error.downcast_ref::<Inconclusive>().is_some() {
        Outcome::UnableToDetermine
    } else {
        Outcome::Fail
    };
    result(name, outcome, format!("{error:#}"), method, remedy)
}
/// Bound both pipes and elapsed time; stderr is private except on failure,
/// when a bounded redacted cause is retained. No shell or auth command runs.
async fn read_limited<R: tokio::io::AsyncRead + Unpin>(
    pipe: R,
    limit: u64,
) -> anyhow::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    pipe.take(limit + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > limit {
        return Err(Inconclusive::OutputLimit.into());
    }
    Ok(bytes)
}
async fn output_in(bin: &str, args: &[&str], path: Option<&str>) -> anyhow::Result<String> {
    use anyhow::{ensure, Context};
    let mut command = Command::new(bin);
    command
        .args(args)
        .env_remove("HERDR_SESSION")
        .env_remove("HERDR_SOCKET_PATH")
        .env_remove("HERDR_MACHINE")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("Install {bin} and put it on PATH"))?;
    let stdout = child.stdout.take().context("diagnostic stdout missing")?;
    let stderr = child.stderr.take().context("diagnostic stderr missing")?;
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        let (stdout, stderr, status) = tokio::try_join!(
            read_limited(stdout, 65536),
            read_limited(stderr, 4096),
            async { Ok::<_, anyhow::Error>(child.wait().await?) }
        )?;
        ensure!(
            status.success(),
            "dependency command failed ({status}): {}",
            redact(&String::from_utf8_lossy(&stderr), 500)
        );
        let value = String::from_utf8(stdout).map_err(|_| Inconclusive::InvalidOutput)?;
        if value.trim().is_empty() {
            return Err(Inconclusive::InvalidOutput.into());
        }
        Ok::<_, anyhow::Error>(value)
    })
    .await;
    let _ = child.kill().await;
    result.map_err(|_| anyhow::Error::new(Inconclusive::Timeout))?
}
async fn snapshot(client: &HerdrClient) -> anyhow::Result<()> {
    let value = output_in(
        &client.bin,
        &["--session", &client.session, "api", "snapshot"],
        client.environment_path(),
    )
    .await?;
    crate::herdr::parse_snapshot(value.as_bytes())
        .map(|_| ())
        .map_err(|e| {
            if e.kind == "bad_output" {
                anyhow::Error::new(Inconclusive::InvalidOutput)
            } else {
                anyhow::anyhow!("{}", e.message)
            }
        })
}
pub(crate) fn version_number(value: &str) -> Option<String> {
    value.split_ascii_whitespace().find_map(|token| {
        let token = token
            .trim_matches(|c| matches!(c, '(' | ')' | ',' | ';'))
            .trim_start_matches('v');
        let base = token.split(['-', '+']).next()?;
        let pieces = base.split('.').collect::<Vec<_>>();
        (pieces.len() == 3
            && pieces
                .iter()
                .all(|n| !n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit())))
        .then(|| base.to_owned())
    })
}
fn dependency(name: &str, observed: anyhow::Result<String>, method: &str, program: &str) -> Check {
    let mut check = match observed {
        Ok(value) => match version_number(&value) {
            Some(version) => result(name, Outcome::Pass, format!("Version {version}; non-version output was discarded"), method, None),
            None => result(name, Outcome::UnableToDetermine, "Command succeeded but its version could not be determined; raw output was discarded", method, None),
        },
        Err(error) => probe_failure(name, error, method, None),
    };
    if check.outcome != Outcome::Pass {
        // Official standalone installers for the Unix execution hosts supported
        // by Drover. These are displayed options, never diagnostic subprocesses.
        if let Some(command) = installer(program) {
            check.remedy = Some(command.into());
            check.guidance = Some(format!("Check the execution PATH and reported failure first. If {program} is missing, this optional vendor installer requires curl and the indicated shell on this host. Review the vendor's platform and version choices before installing. Installation does not update an already installed service's captured PATH or establish authentication.{}", if program == "opencode" { " This installer selects OpenCode v2." } else { "" }));
        } else {
            let quoted = shell_quote(program);
            check.remedy = Some(if program.contains('/') {
                format!("test -x {quoted} && {quoted} --version")
            } else {
                format!("command -v {quoted} && {quoted} --version")
            });
            check.guidance = Some("Verify this exact configured executable on the execution host. Restore the intended executable or select its correct absolute path (Herdr: Settings or --herdr-bin); no installer is assumed for a custom path or Herdr.".into());
        }
    }
    check
}
/// One execution host only. Inputs are configured by the hub/spoke, not raw
/// executable names from an HTTP request. Each child is bounded to five seconds.
pub async fn inspect_host(
    client: &HerdrClient,
    clients: Vec<String>,
    checkouts: Vec<PathBuf>,
) -> Vec<Check> {
    let authentication = async {
        let cwd = std::env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".into());
        let cache = crate::cli_auth::Cache::default();
        let mut observed = Vec::new();
        let mut compatibility = Vec::new();
        for cli in &clients {
            let selection = crate::cli_auth::Selection {
                cli: cli.clone(),
                cwd: cwd.clone(),
                model: None,
                executable: None,
                executable_image: None,
                arguments: Vec::new(),
            };
            let observation = cache
                .observe(
                    &selection,
                    "local",
                    &client.target(),
                    client.environment_path(),
                    true,
                )
                .await;
            compatibility.extend(observation.compatibility_check());
            observed.push(observation.diagnostic_check());
        }
        compatibility.extend(observed);
        compatibility
    };
    let versions = async {
        let mut values = Vec::new();
        for cli in &clients {
            values.push(dependency(
                &format!("{cli} version"),
                output_in(cli, &["--version"], client.environment_path()).await,
                "CLI --version (authentication not checked)",
                cli,
            ));
        }
        values
    };
    let (version, integration, connection, mut checks, mcp, authentication) = tokio::join!(
        output_in(&client.bin, &["--version"], client.environment_path()),
        output_in(
            &client.bin,
            &["integration", "status"],
            client.environment_path()
        ),
        snapshot(client),
        versions,
        mcp_probe(),
        authentication
    );
    checks.extend(authentication);
    checks.insert(
        0,
        dependency("herdr version", version, "Herdr --version", &client.bin),
    );
    match integration {
        Ok(status) => {
            for cli in clients {
                let current = status
                    .lines()
                    .find(|line| line.starts_with(&format!("{cli}:")))
                    .is_some_and(|line| line.contains(": current ("));
                checks.push(result(format!("{cli} session integration"),if current{Outcome::Pass}else{Outcome::Fail},if current{"Herdr integration is current; per-control runtime identity still requires verification"}else{"Herdr integration is missing or stale"},"Herdr integration status",(!current).then(||format!("{} integration install {}",shell_quote(&client.bin),shell_quote(&cli)))));
            }
        }
        Err(error) => checks.push(probe_failure(
            "Herdr integration status",
            error,
            "Herdr integration status",
            Some(format!("{} integration status", shell_quote(&client.bin))),
        )),
    }
    checks.push(match connection {
        Ok(())=>result("herdr connection",Outcome::Pass,"Selected session responds (read-only bounded snapshot)","Herdr --session <configured session> api snapshot",None),
        Err(error)=>{let mut observed=probe_failure("herdr connection",error,"Bounded snapshot of exact configured TUI session",Some(format!("{} --session {} pane list",shell_quote(&client.bin),shell_quote(&client.session))));observed.detail.push_str(". Check the selected Herdr instance and --herdr-session. No fallback was attempted");observed}
    });
    let observed = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || checkout_checks(checkouts)),
    )
    .await;
    match observed {Ok(Ok(values))=>checks.extend(values),_=>checks.push(result("checkout metadata",Outcome::UnableToDetermine,"Checkout metadata could not be observed within five seconds; no directory contents were read","Bounded filesystem metadata worker",None))}
    let mut mcp=match mcp {Ok(())=>check("MCP stdio protocol",true,"Read-only initialize/tools-list prerequisite probe only; this does not establish any agent client connection"),Err(error)=>probe_failure("MCP stdio protocol",error,"MCP initialize and tools/list only",None)};
    mcp.context = "execution-host MCP prerequisite".into();
    checks.push(mcp);
    bind(checks, "local", Some(&client.target()), None)
}
fn checkout_checks(checkouts: Vec<PathBuf>) -> Vec<Check> {
    let omitted = checkouts.len() > crate::MAX_CHECKOUTS;
    let mut checks = Vec::new();
    for path in checkouts.into_iter().take(crate::MAX_CHECKOUTS) {
        let observed = (|| -> anyhow::Result<()> {
            anyhow::ensure!(path.is_absolute(), "checkout must be an absolute path");
            anyhow::ensure!(
                std::fs::metadata(&path)?.is_dir(),
                "checkout is not a directory"
            );
            std::fs::read_dir(&path)?;
            std::fs::metadata(path.join("."))?;
            Ok(())
        })();
        checks.push(result(
            format!("checkout {}", path.display()),
            if observed.is_ok() {
                Outcome::Pass
            } else {
                Outcome::Fail
            },
            observed
                .err()
                .map(|e| format!("{e:#}. Create/fix the checkout on its execution host"))
                .unwrap_or_else(|| "Readable and traversable absolute directory".into()),
            "Directory metadata/read permission; contents not read",
            Some(format!(
                "ls -ld -- {}",
                shell_quote(&path.to_string_lossy())
            )),
        ));
    }
    if omitted {
        checks.push(checkout_limit_check());
    }
    checks
}
/// The check reported when more checkouts were requested than the bound allows.
pub fn checkout_limit_check() -> Check {
    result("checkout limit",Outcome::UnableToDetermine,"Additional checkout paths were not observed because the 32-path bound was reached; narrow the requested scope","Bounded checkout selection",None)
}
/// The check reported when a requested checkout path exceeds the length bound.
pub fn checkout_path_length_check() -> Check {
    result(
        "checkout path length",
        Outcome::UnableToDetermine,
        format!(
            "A checkout path longer than {} bytes was not observed; shorten or reconfigure it",
            crate::MAX_PATH_BYTES
        ),
        "Bounded checkout selection",
        None,
    )
}
fn resolve_executable(program: &str, path: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let usable = |candidate: PathBuf| {
        std::fs::metadata(&candidate)
            .ok()
            .filter(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .and_then(|_| std::fs::canonicalize(candidate).ok())
    };
    if program.contains('/') {
        return Path::new(program)
            .is_absolute()
            .then(|| usable(PathBuf::from(program)))
            .flatten();
    }
    std::env::split_paths(path)
        .filter(|p| p.is_absolute())
        .find_map(|p| usable(p.join(program)))
}
pub(crate) fn service_path_check(
    program: &str,
    captured: &str,
    invoking: &str,
    layout: &crate::paths::Layout,
) -> Check {
    let service = resolve_executable(program, captured);
    let current = resolve_executable(program, invoking);
    let (outcome, detail) = if let Some(path) = service {
        (
            Outcome::Pass,
            format!(
                "Executable available in captured service context: {}",
                path.display()
            ),
        )
    } else if let Some(path) = current {
        (Outcome::Warn,format!("Missing from captured service PATH; {PATH_RESOLVES}: {}. This does not prove the owner's interactive shell context",path.display()))
    } else {
        (Outcome::Warn,"Missing from captured service PATH; no verified alternative in this invoking process. No shell profiles were read".into())
    };
    let mut check = result(
        format!("service PATH: {program}"),
        outcome,
        detail,
        "Executable metadata in captured service PATH versus invoking process PATH",
        (outcome != Outcome::Pass)
            .then(|| format!("drover service status{}", layout.state_dir_args())),
    );
    if outcome != Outcome::Pass {
        check.guidance = Some("Inspect this exact installation's captured PATH with the status command. An executable available to another process does not change the service environment. If changing the installation, use the intended environment and preserve this state directory; doctor makes no service changes.".into());
    }
    check
}
/// Filesystem-only comparison. Never starts/queries a native manager, sources
/// a shell profile, or assumes an interactive login's environment is available.
pub async fn inspect_service_environment(
    layout: &crate::paths::Layout,
    configured_herdr: &str,
) -> Vec<Check> {
    let layout = layout.clone();
    let configured = configured_herdr.to_owned();
    match tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || service_environment(&layout, &configured)),
    )
    .await
    {
        Ok(Ok(checks)) => checks,
        _ => vec![result(
            "service environment",
            Outcome::UnableToDetermine,
            "Service metadata could not be observed within five seconds",
            "Bounded filesystem metadata worker",
            None,
        )],
    }
}
fn service_environment(layout: &crate::paths::Layout, configured_herdr: &str) -> Vec<Check> {
    let dir = layout.state.as_path();
    let canonical = match std::fs::canonicalize(dir) {
        Ok(path) => path,
        Err(error) => {
            return vec![result(
                "service environment",
                Outcome::UnableToDetermine,
                format!("Selected state directory is unavailable: {error}"),
                "Read-only selected state directory metadata",
                Some(format!("ls -ld -- {}", shell_quote(&dir.to_string_lossy()))),
            )]
        }
    };
    let dir = canonical.as_path();
    let mut layout = layout.clone();
    layout.state = canonical.clone();
    let layout = &layout;
    let mut checks = Vec::new();
    match crate::service::installation(layout) {
        Ok(None)=>checks.push(result("service environment",Outcome::Pass,"No native service installation for this state; dependency checks use this execution process PATH","Read-only installation manifest lookup",None)),
        Err(error)=>checks.push(result("service environment",Outcome::UnableToDetermine,format!("Installation identity could not be verified: {error:#}"),"Validate selected installation metadata and definition bytes",Some(format!("drover service status{}",layout.state_dir_args())))),
        Ok(Some(installed))=>{
            let captured=crate::service::captured_path(&installed);
            let invoking=std::env::var("PATH").unwrap_or_default();
            let selected=crate::service::runtime_herdr(&installed,configured_herdr);
            for program in [selected.as_str(),"claude","codex","opencode"] {
                checks.push(service_path_check(program,captured,&invoking,layout));
            }
        }
    }
    if let Some(warning) = crate::paths::socket_length_warning(&crate::state::socket_path(dir)) {
        checks.push(result(
            "hub socket path length",
            Outcome::Warn,
            warning,
            "State directory path length against the Unix socket limit",
            None,
        ));
    }
    for c in &mut checks {
        c.context = "selected native hub service environment".into();
    }
    checks
}
/// Whether the hub log (`hub.log` in the state tier) can be created and appended
/// to. A create/append probe on a scratch file; the log's contents are never read.
/// Nothing is reported for a state directory that does not exist yet.
pub fn log_checks(layout: &crate::paths::Layout) -> Vec<Check> {
    match crate::log::writable(&layout.state) {
        None => Vec::new(),
        Some(Ok(())) => vec![result(
            "hub log",
            Outcome::Pass,
            format!(
                "{} is writable",
                layout.state.join(crate::log::FILE).display()
            ),
            "Create and append probe on a scratch file; log contents are never read",
            None,
        )],
        Some(Err(error)) => vec![result(
            "hub log",
            Outcome::Warn,
            format!(
                "{} is not writable ({error}); the hub runs without logging",
                layout.state.join(crate::log::FILE).display()
            ),
            "Create and append probe on a scratch file; log contents are never read",
            Some(format!(
                "make {} writable by the user that runs the hub",
                layout.state.display()
            )),
        )],
    }
}
/// Read-only checks of where Drover keeps its files: a legacy one-directory
/// layout, the configuration and registry files, and a lost `state.json`.
/// Nothing is created.
pub fn layout_checks(state_dir: Option<&Path>) -> Vec<Check> {
    let (layout, legacy, found) = crate::paths::Layout::legacy_found(
        state_dir.map(Path::to_path_buf),
        crate::paths::state_dir_env(),
    );
    if !found.is_empty() {
        return vec![result(
            "legacy data layout",
            Outcome::Fail,
            crate::migrate::detail(&legacy, &found),
            "config.json, state.json or ledger.jsonl directly in the legacy directory, with no new-tier file",
            Some("drover doctor --fix --yes".into()),
        )];
    }
    // One parse of the registry feeds both checks.
    let registry = crate::registry::RegistryHandle::open(&layout.registry_file());
    let mut checks = registry_checks(&layout, &registry);
    checks.extend(config_checks(&layout, &registry));
    if !layout.state_file().exists()
        && (layout.registry_file().exists() || layout.ledger_file().exists())
    {
        checks.push(result(
            "machine state",
            Outcome::Warn,
            format!(
                "{} is missing. Drover starts without it. Run history, slugs, hosts and checkouts are intact (ledger and registry), but open questions, continuation receipts, map claims and live run identity (sessions, panes) are lost: runs show as history only, and a map ticket whose claim was lost can be claimed again",
                layout.state_file().display()
            ),
            "state.json existence against the registry and ledger",
            None,
        ));
    }
    checks
}

/// The registry as `RegistryHandle::open` read it: parsed once, then shared.
pub type OpenedRegistry =
    anyhow::Result<Option<(crate::registry::RegistryHandle, crate::registry::Registry)>>;
/// Read-only check of `registry.toml`: it must parse, and every run's workstream
/// id should be in it. A registry that does not exist is not a finding.
pub fn registry_checks(layout: &crate::paths::Layout, opened: &OpenedRegistry) -> Vec<Check> {
    let path = layout.registry_file();
    let loaded = match opened {
        Ok(None) => return Vec::new(),
        Ok(Some((_, registry))) => registry,
        Err(error) => {
            return vec![result(
                "registry file",
                Outcome::Fail,
                format!("{error:#}. The hub will not start until this is fixed; it never rewrites a file it could not parse"),
                "registry.toml parsed with the hub's startup validation",
                None,
            )];
        }
    };
    let known: std::collections::BTreeSet<&str> =
        loaded.workstreams.iter().map(|w| w.id.as_str()).collect();
    let unknown: std::collections::BTreeSet<String> = std::fs::read(layout.state_file())
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|state| {
            state.get("runs")?.as_array().map(|runs| {
                runs.iter()
                    .filter_map(|run| run.get("workstream_id")?.as_str())
                    .filter(|id| !known.contains(id))
                    .map(str::to_string)
                    .collect()
            })
        })
        .unwrap_or_default();
    if unknown.is_empty() {
        return vec![check(
            "registry file",
            true,
            format!("{} parsed", path.display()),
        )];
    }
    let ids = unknown.iter().cloned().collect::<Vec<_>>().join(", ");
    vec![result(
        "registry unknown workstreams",
        Outcome::Warn,
        format!(
            "Runs refer to workstream ids missing from {}: {ids}. They show as read-only \"unknown workstream\" entries; restore the entry or its id to repair",
            path.display()
        ),
        "Run workstream ids compared with registry.toml",
        None,
    )]
}
/// Read-only check of `config.toml` and `settings.toml` with the hub's startup
/// validation, and of a leftover failed-rollback marker. Files that do not
/// exist are not a finding: missing means built-in defaults.
pub fn config_checks(layout: &crate::paths::Layout, opened: &OpenedRegistry) -> Vec<Check> {
    let mut checks = Vec::new();
    let marker = layout.state.join(crate::settings::ROLLBACK_MARKER);
    if let Ok(detail) = std::fs::read_to_string(&marker) {
        checks.push(result(
            "configuration rollback",
            Outcome::Warn,
            format!("{} Compare config.toml, settings.toml and registry.toml with what you expect, then delete {} to clear this", detail.trim(), marker.display()),
            "Marker left by a settings save whose rollback failed",
            None,
        ));
    }
    let toml = layout.config.join(crate::settings::CONFIG_TOML).exists()
        || layout.config.join(crate::settings::SETTINGS_TOML).exists();
    if !toml {
        return checks;
    }
    let registry = opened
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .map(|(handle, parsed)| (handle.clone(), parsed));
    match crate::settings::Settings::open_in(&layout.config, &layout.state, Default::default(), registry) {
        Ok(_) => checks.push(check(
            "configuration files",
            true,
            "config.toml and settings.toml parsed and validated",
        )),
        Err(error) => checks.push(result(
            "configuration files",
            Outcome::Fail,
            format!("{error:#}. The hub will not start until this is fixed; it never rewrites a file it could not parse"),
            "config.toml and settings.toml parsed with the hub's startup validation",
            None,
        )),
    }
    checks
}
pub(crate) fn connection_observation(remote: bool) -> Check {
    let mut observed = if remote {
        check("SSH spoke connection",true,"Exact configured SSH relay, spoke pin and target verified. Diagnostic copy saved no binding or SSH trust change")
    } else {
        check("MCP hub socket",true,"Read-only owner diagnostics reached this hub Unix socket. This is a transport prerequisite, not proof of any agent client attachment")
    };
    observed.context = if remote {
        "managed host transport"
    } else {
        "hub MCP transport prerequisite"
    }
    .into();
    observed
}
pub fn unavailable(
    host: &str,
    target: Option<&crate::herdr::HerdrTarget>,
    detail: &str,
    remedy: Option<String>,
) -> Report {
    let mut check = result(
        "host diagnostics",
        if target.is_some_and(|t| t.ensure_supported().is_err()) {
            Outcome::Fail
        } else {
            Outcome::UnableToDetermine
        },
        detail,
        "Existing configured host route; no fallback or setup change",
        remedy,
    );
    check.guidance = Some("Review the stored target and execution host in Settings; no fallback or setup change was attempted. Any command shown checks only the configured transport executable, not target support or authentication.".into());
    Report::new(bind(vec![check], host, target, None))
}
pub async fn diagnose(o: Options) -> Vec<Check> {
    // Validate remote selection before any standalone or remote subprocess.
    // Invalid remote options must not look like a Local diagnostic result.
    let remote_config = o.host.as_ref().map(|target| RemoteConfig {
        id: "doctor".into(),
        target: target.clone(),
        ssh_bin: o.ssh_bin.clone(),
        remote_drover: o.remote_drover.clone(),
        spoke_socket: o.spoke_socket.clone(),
    });
    if let Some(cfg) = remote_config.as_ref() {
        if let Err(error) = cfg.validate() {
            let mut invalid = result("SSH spoke connection", Outcome::Fail,
                format!("{error:#}. Check the SSH target and remote executable; no Local or SSH probe was attempted and doctor does not change SSH trust"),
                "Validate supplied remote configuration without executing commands", None);
            invalid.context = "remote configuration validation; Herdr target unverified".into();
            return Report::new(bind(vec![invalid], &cfg.target, None, None)).checks;
        }
    }
    // The probe check stays first: the target assignment below and Report::new
    // both address checks[0].
    let mut checks = vec![check(
        "standalone TUI probe target",
        true,
        format!(
            "Explicit standalone probe selection: tui · session {} · socket selected by session · machine local to execution host. This does not identify or retarget a stored hub/run target",
            o.herdr_session
        ),
    )];
    checks.push(check(
        "Drover build",
        true,
        format!("This binary: {}", crate::spoke::BUILD_LABEL),
    ));
    let standalone = crate::herdr::HerdrTarget::tui(&o.herdr_session);
    let standing = standing::Standing::of(&o);
    let clients = if o.cli.is_empty() {
        crate::workflow::SUPPORTED_CLIS.map(str::to_owned).to_vec()
    } else {
        o.cli.clone()
    };
    checks.extend(
        inspect_host(
            &HerdrClient::new(&o.herdr_bin, &o.herdr_session),
            clients,
            o.checkout,
        )
        .await,
    );
    checks.extend(standing.iter().flat_map(standing::Standing::checks));
    checks.extend(layout_checks(o.state_dir.as_deref()));
    let layout = crate::paths::Layout::resolve(o.state_dir.clone(), crate::paths::state_dir_env());
    checks.extend(log_checks(&layout));
    checks.extend(inspect_service_environment(&layout, &o.herdr_bin).await);
    if let Some(socket) = o.socket {
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            daemon::call(&socket, &daemon::Request::Overview),
        )
        .await;
        let (connected, detail) = match result {
            Ok(Ok(value)) if value["ok"] == true => (
                true,
                "Hub socket responds; use the per-run generated MCP config on this host".into(),
            ),
            Ok(Ok(value)) => (
                false,
                format!(
                    "Hub refused connectivity probe: {}",
                    value["error"].as_str().unwrap_or("invalid reply")
                ),
            ),
            Ok(Err(error)) => (
                false,
                format!("{error:#}. Start the hub and use its generated socket configuration"),
            ),
            Err(error) => (false, format!("Hub connectivity probe timed out: {error}")),
        };
        checks.push(check("MCP hub socket", connected, detail));
        if connected && o.run.is_none() {
            let hosts = tokio::time::timeout(
                Duration::from_secs(5),
                daemon::call(&socket, &daemon::Request::Hosts),
            )
            .await;
            match hosts {
                Ok(Ok(value)) if value["ok"] == true && value["hosts"].is_array() => {
                    for host in value["hosts"].as_array().unwrap() {
                        let id = host["id"].as_str().unwrap_or("unknown host");
                        let mut observed = stored_target_check(
                            format!("hub Herdr target: {id}"),
                            host.get("herdr_target"),
                        );
                        observed.host = id.into();
                        checks.push(observed);
                    }
                }
                _ => checks.push(stored_target_check("hub Herdr target", None)),
            }
        }
        if let Some(id) = o.run {
            let first_run_check = checks.len();
            let summary = match tokio::time::timeout(
                Duration::from_secs(5),
                daemon::call(
                    &socket,
                    &daemon::Request::RunSummaryV1 {
                        run_id: id.to_owned(),
                    },
                ),
            )
            .await
            {
                Ok(Ok(value)) if value["ok"] == true => Some(value),
                _ => None,
            };
            let run = summary.as_ref().and_then(|v| v.get("run"));
            checks.push(stored_target_check(
                "run Herdr target",
                run.and_then(|run| run.get("herdr_target")),
            ));
            checks.push(check("run target verification", run.is_some_and(|run| run["verification"]["state"] == "verified"),
                run.map(|run| format!("Stored run on host {}: {}. {}. The standalone TUI probe uses session {} independently", run["host"].as_str().unwrap_or("unknown"), run["verification"]["state"].as_str().unwrap_or("unknown"), run["verification"]["reason"].as_str().unwrap_or("No live verification available"), o.herdr_session))
                    .unwrap_or_else(|| "Run lookup unavailable; stored target and live verification remain unverified".into())));
            let available = run.is_some_and(|r| {
                r["host"] == "local"
                    && r["adopted"] == false
                    && r["status"] == "running"
                    && r["verification"]["state"] == "verified"
            });
            checks.push(check("MCP run scope", available,
                if available { "Verified running local launched run; scope prerequisite is available" }
                else { "MCP connectivity is unverified. Use a running, verified local launched run and its hub socket; failed/startup runs and adopted panes cannot establish a connected MCP client" }));
            let reported = available
                .then(|| run.unwrap()["reported_ms"].as_u64())
                .flatten();
            checks.push(check("MCP run report evidence", reported.is_some(),
                reported.map(|at| format!("Run reported through its scoped MCP at Unix ms {at}. This is last-known communication; current CLI attachment remains unverified"))
                    .unwrap_or_else(|| "MCP connectivity is unverified: no usable run-scoped report evidence. Check the generated per-run MCP configuration and ask this agent to call drover_report_status; a generic catalog probe does not prove client connectivity".into())));
            let host = run.and_then(|r| r["host"].as_str()).unwrap_or("unknown");
            let target = run
                .and_then(|r| r.get("herdr_target"))
                .and_then(|v| serde_json::from_value::<crate::herdr::HerdrTarget>(v.clone()).ok());
            for check in &mut checks[first_run_check..] {
                check.host = host.into();
                if check.target.is_none() {
                    check.target = target.clone();
                }
                check.context =
                    "hub-recorded run-scoped observation; live client attachment is unverified"
                        .into();
            }
        }
    }
    if let Some(cfg) = remote_config {
        let remote = cfg.target.clone();
        let remote_binary = cfg.remote_drover.clone();
        let link = Link::diagnostic(cfg);
        let spoke_build = link.spoke_build().await;
        let ok = spoke_build.is_some();
        let target = link.status().herdr_target;
        let target_check = stored_target_check(
            "remote herdr target",
            target
                .as_ref()
                .map(serde_json::to_value)
                .transpose()
                .unwrap()
                .as_ref(),
        );
        let connection = check(
            "SSH spoke connection",
            ok,
            if ok {
                format!("SSH relay and protocol handshake succeeded; doctor did not save a binding. Hub still enforces its pinned spoke ID. Spoke build: {}; hub build: {}", spoke_build.as_deref().unwrap_or("unknown build"), crate::spoke::BUILD_LABEL)
            } else {
                format!("{}. Check BatchMode SSH, host keys, remote Drover executable and running spoke/socket. Doctor does not change SSH trust",link.status().detail)
            },
        );
        checks.extend(bind(
            vec![target_check, connection],
            &remote,
            target.as_ref(),
            None,
        ));
        if ok {
            if let Some(target) = target {
                match link.diagnostics(&target,Vec::new()).await {
                        Ok(remote_checks)=>checks.extend(bind(remote_checks,&remote,Some(&target),Some(&remote))),
                        Err(error)=>checks.extend(unavailable(&remote,Some(&target),&format!("Remote host checks unavailable: {}. No Local probe was substituted",error.message),Some(remote_version_remedy(&remote, &remote_binary))).checks),
                    }
            }
        }
    }
    checks[0].target = Some(standalone);
    Report::new(checks).checks
}
fn validate_probe_responses(responses: &[serde_json::Value]) -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    ensure!(
        responses.len() == 2
            && responses
                .iter()
                .all(|v| v["jsonrpc"] == "2.0" && v["result"].is_object()),
        "MCP handshake/catalog unavailable"
    );
    let initialize = responses
        .iter()
        .find(|v| v["id"] == 1)
        .context("MCP initialize response ID missing")?;
    let catalog = responses
        .iter()
        .find(|v| v["id"] == 2)
        .context("MCP tools/list response ID missing")?;
    ensure!(
        initialize["result"]["protocolVersion"]
            .as_str()
            .is_some_and(|v| !v.is_empty()),
        "MCP protocol version missing"
    );
    let tools = catalog["result"]["tools"]
        .as_array()
        .context("MCP tools catalog missing")?;
    for name in [
        "drover_report_status",
        "drover_report_artifact",
        "drover_report_push",
        "drover_ask_question",
        "drover_get_answer",
    ] {
        ensure!(
            tools.iter().any(|tool| tool["name"] == name),
            "MCP tools catalog missing {name}"
        );
    }
    Ok(())
}
async fn mcp_probe() -> anyhow::Result<()> {
    use anyhow::ensure;
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "mcp",
            "--socket",
            "/nonexistent-doctor-probe",
            "--run",
            "doctor-probe",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        let mut input = child.stdin.take().unwrap();
        input.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"clientInfo\":{\"name\":\"doctor\",\"version\":\"1\"}}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n").await?;
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut responses=Vec::new();
        for _ in 0..2 {
            use tokio::io::AsyncReadExt;
            let mut line = String::new();
            (&mut reader).take(65537).read_line(&mut line).await?;
            ensure!(line.len() <= 65536, "MCP probe response too large");
            let v: serde_json::Value = serde_json::from_str(&line)?;
            responses.push(v);
        }
        validate_probe_responses(&responses)
    }).await.map_err(|_|anyhow::Error::new(Inconclusive::Timeout))?;
    let _ = child.kill().await;
    result
}

/// How a fix is gated. `Confirm` fixes run only with `--yes`; doctor never prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixClass {
    Auto,
    Confirm,
}
/// Fix order: Herdr integration, then vendor installers (they feed later
/// checks), then the service PATH refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    HerdrIntegration,
    VendorInstaller,
    PathRefresh,
}
/// One row of the fixed table, bound to a program and arguments. Built only
/// from a check name, outcome and host, never from `remedy` or `guidance`.
#[derive(Debug, Clone)]
pub struct Fix {
    pub stage: Stage,
    pub class: FixClass,
    pub program: String,
    pub args: Vec<String>,
    /// `None` runs here; `Some(ssh target)` is shown as a bound ssh command only.
    pub host: Option<String>,
    pub timeout: Duration,
    /// Set when a vendor CLI already sits at one of its install locations: the
    /// installer is then reported as "installed but not on PATH", never run.
    pub installed_at: Option<PathBuf>,
    /// Why this fix must not run (HOME unusable, so the install-location probe
    /// cannot be trusted). Reported as a skip even with `--yes`.
    pub blocked: Option<String>,
    /// A second command run with the same program only if this one succeeds
    /// (the PATH refresh: uninstall, then install).
    pub then: Option<Vec<String>>,
    /// State directory to re-probe when the first command fails, to learn
    /// whether the service is known to be gone.
    pub recheck: Option<crate::paths::Layout>,
}
impl Fix {
    /// Every command of this fix in run order, as displayed.
    pub fn commands(&self) -> Vec<String> {
        let mut commands = vec![self.render(&self.args)];
        if let Some(args) = &self.then {
            commands.push(self.render(args));
        }
        commands
    }
    /// The command exactly as it will run (or, for a remote host, be shown).
    pub fn display(&self) -> String {
        self.render(&self.args)
    }
    fn render(&self, args: &[String]) -> String {
        let words = std::iter::once(&self.program)
            .chain(args)
            .map(|w| shell_quote(w))
            .collect::<Vec<_>>()
            .join(" ");
        match &self.host {
            Some(remote) => ssh_command(remote, &words),
            None => words,
        }
    }
}
const HERDR_INTEGRATION_TIMEOUT: Duration = Duration::from_secs(60);
const INSTALLER_TIMEOUT: Duration = Duration::from_secs(300);
const SERVICE_TIMEOUT: Duration = Duration::from_secs(60);
/// The vendor CLIs doctor can fix: the official standalone installer (shown as
/// the remedy and run by the fix table, so the two cannot drift apart) and where
/// that installer puts the executable, relative to HOME. A CLI found at a
/// location but missing from PATH is reported, not reinstalled.
const VENDORS: &[(&str, &str, &[&str])] = &[
    (
        "claude",
        "curl -fsSL https://claude.ai/install.sh | bash",
        &[".local/bin/claude", ".claude/local/claude"],
    ),
    (
        "codex",
        "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
        &[".local/bin/codex", ".codex/bin/codex"],
    ),
    (
        "opencode",
        "curl -fsSL https://opencode.ai/v2/install | bash",
        &[".opencode/bin/opencode", ".local/bin/opencode"],
    ),
];
fn vendor(cli: &str) -> Option<&'static (&'static str, &'static str, &'static [&'static str])> {
    VENDORS.iter().find(|v| v.0 == cli)
}
pub fn installer(program: &str) -> Option<&'static str> {
    vendor(program).map(|v| v.1)
}
fn installed_at(home: &Path, cli: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    vendor(cli)?.2.iter().map(|r| home.join(r)).find(|p| {
        std::fs::metadata(p)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    })
}
/// The ssh target a check was observed on, or None for the local host.
fn remote_host(check: &Check) -> Option<String> {
    (check.host != "local").then(|| check.host.clone())
}
/// The fix table: check name + outcome (+ the Herdr version check passing on
/// the same host) to a command. Rows for hosts other than "local" are bound to
/// ssh for display; the remote Herdr executable is the spoke default `herdr`.
pub fn plan(checks: &[Check], herdr_bin: &str, home: Option<&Path>) -> Vec<Fix> {
    plan_with(checks, herdr_bin, home, None)
}
/// What the service PATH refresh needs: the selected layout, the
/// drover executable to run, and why it must not run (computed by the caller).
#[derive(Debug, Clone)]
pub struct RefreshContext {
    pub layout: crate::paths::Layout,
    pub drover: String,
}
/// Reads the service state for the PATH refresh. Tests substitute a fake.
pub trait RefreshProbe {
    /// Why the refresh must not run for this state directory, if so.
    fn blocker(
        &self,
        layout: &crate::paths::Layout,
    ) -> impl std::future::Future<Output = Option<String>> + Send;
    /// Whether the service installation is not known to be gone for this state
    /// directory: `false` only when its absence is verified, so an installation
    /// that cannot be verified reads as `true`.
    fn installed(
        &self,
        layout: &crate::paths::Layout,
    ) -> impl std::future::Future<Output = bool> + Send;
}
pub struct SystemProbe;
impl RefreshProbe for SystemProbe {
    async fn blocker(&self, layout: &crate::paths::Layout) -> Option<String> {
        crate::service::path_refresh_blocker(layout).await
    }
    async fn installed(&self, layout: &crate::paths::Layout) -> bool {
        // An installation that cannot be verified is not known to be gone, so the
        // caller words that case as "not known to be removed", never "still installed".
        !matches!(crate::service::installation(layout), Ok(None))
    }
}
/// The check detail that says the invoking PATH resolves the program. One
/// definition shared by the producer (`service_path_check`) and the fix table.
const PATH_RESOLVES: &str = "verified executable in this invoking process PATH";
pub fn plan_with(
    checks: &[Check],
    herdr_bin: &str,
    home: Option<&Path>,
    refresh: Option<&RefreshContext>,
) -> Vec<Fix> {
    let mut fixes = Vec::new();
    // Unset, empty or relative HOME would probe the wrong tree (or none): an
    // unusable HOME blocks the local installers instead of installing blind.
    let usable_home = home.filter(|h| !h.as_os_str().is_empty() && h.is_absolute());
    for check in checks {
        if let Some(cli) = check.check.strip_suffix(" version") {
            if check.outcome == Outcome::Fail {
                if let Some(command) = installer(cli) {
                    let host = remote_host(check);
                    let remote = host.is_some();
                    fixes.push(Fix {
                        stage: Stage::VendorInstaller,
                        class: FixClass::Confirm,
                        program: "bash".into(),
                        // pipefail: a failed download must not look like success.
                        args: vec!["-c".into(), format!("set -o pipefail; {command}")],
                        host,
                        timeout: INSTALLER_TIMEOUT,
                        installed_at: if remote {
                            None
                        } else {
                            usable_home.and_then(|h| installed_at(h, cli))
                        },
                        blocked: (!remote && usable_home.is_none()).then(|| {
                            "cannot probe install locations: HOME is not an absolute path".into()
                        }),
                        then: None,
                        recheck: None,
                    });
                }
            }
            continue;
        }
        let Some(cli) = check.check.strip_suffix(" session integration") else {
            continue;
        };
        if check.outcome != Outcome::Fail || vendor(cli).is_none() {
            continue;
        }
        let version_passes = checks.iter().any(|c| {
            c.check == "herdr version" && c.host == check.host && c.outcome == Outcome::Pass
        });
        if !version_passes {
            continue;
        }
        let host = remote_host(check);
        fixes.push(Fix {
            stage: Stage::HerdrIntegration,
            class: FixClass::Auto,
            program: if host.is_some() { "herdr" } else { herdr_bin }.into(),
            args: vec!["integration".into(), "install".into(), cli.into()],
            host,
            timeout: HERDR_INTEGRATION_TIMEOUT,
            installed_at: None,
            blocked: None,
            then: None,
            recheck: None,
        });
    }
    if let Some(refresh) = refresh {
        let applies = checks.iter().any(|c| {
            c.check.starts_with("service PATH: ")
                && c.outcome == Outcome::Warn
                && c.host == "local"
                && c.detail.contains(PATH_RESOLVES)
        });
        if applies {
            let service = |action: &str| {
                let mut args = vec!["service".to_string(), action.into()];
                if let Some(flag) = refresh.layout.state_dir_flag() {
                    args.push("--state-dir".into());
                    args.push(flag.to_string_lossy().into_owned());
                }
                args
            };
            fixes.push(Fix {
                stage: Stage::PathRefresh,
                class: FixClass::Confirm,
                program: refresh.drover.clone(),
                args: service("uninstall"),
                host: None,
                timeout: SERVICE_TIMEOUT,
                installed_at: None,
                blocked: None,
                then: Some(service("install")),
                recheck: Some(refresh.layout.clone()),
            });
        }
    }
    order(&mut fixes);
    fixes
}
/// Stable by stage: rows keep check order within a stage.
fn order(fixes: &mut [Fix]) {
    fixes.sort_by_key(|f| f.stage);
}
#[derive(Debug)]
pub enum RunResult {
    Exited { code: Option<i32>, output: String },
    TimedOut,
    SpawnFailed(String),
}
/// Runs one fix command. Tests substitute a fake; no test installs anything.
pub trait FixRunner {
    fn run(
        &self,
        program: &str,
        args: &[String],
        timeout: Duration,
    ) -> impl std::future::Future<Output = RunResult> + Send;
}
pub struct SystemRunner;
impl FixRunner for SystemRunner {
    async fn run(&self, program: &str, args: &[String], timeout: Duration) -> RunResult {
        let mut command = Command::new(program);
        command
            .args(args)
            .env_remove("HERDR_SESSION")
            .env_remove("HERDR_SOCKET_PATH")
            .env_remove("HERDR_MACHINE")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        // Own process group, so a timeout can kill the fix's descendants too.
        command.process_group(0);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return RunResult::SpawnFailed(format!("{error}")),
        };
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // The fix's own output goes to stderr, never to doctor's JSON stdout.
        let work = async {
            let (out, err, status) = tokio::join!(
                capture(stdout, FIX_OUTPUT_LIMIT),
                capture(stderr, FIX_OUTPUT_LIMIT),
                child.wait()
            );
            status.map(|status| (status, out, err))
        };
        match tokio::time::timeout(timeout, work).await {
            Err(_) => {
                if let Some(pid) = pid {
                    // SAFETY: killpg on the group this runner created.
                    unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
                }
                let _ = child.kill().await;
                RunResult::TimedOut
            }
            Ok(Err(error)) => RunResult::SpawnFailed(format!("{error}")),
            Ok(Ok((status, out, err))) => RunResult::Exited {
                code: status.code(),
                output: format!(
                    "{}{}",
                    String::from_utf8_lossy(&out),
                    String::from_utf8_lossy(&err)
                ),
            },
        }
    }
}
const FIX_OUTPUT_LIMIT: usize = 8192;
/// Keep the first `limit` bytes and drain the rest so the child never blocks.
async fn capture<R: tokio::io::AsyncRead + Unpin>(pipe: Option<R>, limit: usize) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let Some(mut pipe) = pipe else {
        return Vec::new();
    };
    let mut kept = Vec::new();
    let mut buffer = [0u8; 4096];
    while let Ok(n) = pipe.read(&mut buffer).await {
        if n == 0 {
            break;
        }
        let room = limit.saturating_sub(kept.len());
        kept.extend_from_slice(&buffer[..n.min(room)]);
    }
    kept
}
/// What `execute` did: whether any local fix ran, and the checks to add to the
/// re-check for failures that must not be lost (a service left uninstalled).
#[derive(Debug, Default)]
pub struct Executed {
    pub ran: bool,
    pub failures: Vec<Check>,
}
fn report(err: &mut dyn std::io::Write, timeout: Duration, reply: &RunResult) -> bool {
    match reply {
        RunResult::Exited { code: Some(0), .. } => {
            let _ = writeln!(err, "  ok");
            return true;
        }
        RunResult::Exited { code, output } => {
            let status = code.map_or("signal".to_string(), |c| format!("exit {c}"));
            let _ = writeln!(err, "  failed ({status}): {}", redact(output, 500));
        }
        RunResult::TimedOut => {
            let _ = writeln!(err, "  timed out after {}s", timeout.as_secs());
        }
        RunResult::SpawnFailed(reason) => {
            let _ = writeln!(err, "  could not start: {}", redact(reason, 300));
        }
    }
    false
}
fn lost_service(install: &str) -> Check {
    result(
        "service PATH refresh",
        Outcome::Fail,
        "The service was uninstalled but the reinstall did not complete; no service is installed for this state directory. Run the remedy to install it again (after `service uninstall` if it reports an existing unit)",
        "Fixed-table service PATH refresh",
        Some(install.to_owned()),
    )
}
/// Runs the fixes. Progress and results go to `err`.
pub async fn execute<R: FixRunner, P: RefreshProbe>(
    fixes: &[Fix],
    yes: bool,
    dry_run: bool,
    runner: &R,
    probe: &P,
    err: &mut dyn std::io::Write,
) -> Executed {
    let mut done = Executed::default();
    for fix in fixes {
        let commands = fix.commands();
        let command = &commands[0];
        if fix.host.is_some() {
            let _ = writeln!(err, "would run on remote host: {command}");
            continue;
        }
        if let Some(reason) = &fix.blocked {
            let _ = writeln!(err, "$ {}\n  skipped, {reason}", commands.join("\n$ "));
            continue;
        }
        if let Some(found) = &fix.installed_at {
            let _ = writeln!(
                err,
                "installed but not on PATH: {} (installer not run; add its directory to PATH)",
                found.display()
            );
            continue;
        }
        if fix.class == FixClass::Confirm && !yes {
            let _ = writeln!(err, "$ {}\n  skipped, needs --yes", commands.join("\n$ "));
            continue;
        }
        if dry_run {
            for command in &commands {
                let _ = writeln!(err, "would run: {command}");
            }
            continue;
        }
        // Only now, for a fix that will really run, read the service state. This
        // check and the uninstall below are not atomic: the service can change in
        // between (a hub started or the unit removed), and nothing re-checks it.
        if let Some(layout) = &fix.recheck {
            if let Some(reason) = probe.blocker(layout).await {
                let _ = writeln!(err, "$ {}\n  skipped, {reason}", commands.join("\n$ "));
                continue;
            }
        }
        // Every command is shown before the first one runs.
        for command in &commands {
            let _ = writeln!(err, "$ {command}");
        }
        done.ran = true;
        let first = runner.run(&fix.program, &fix.args, fix.timeout).await;
        if !report(err, fix.timeout, &first) {
            if fix.then.is_some() {
                // A failed or killed uninstall may still have removed the unit.
                let gone = match &fix.recheck {
                    Some(layout) => !probe.installed(layout).await,
                    None => false,
                };
                if gone {
                    let _ = writeln!(
                        err,
                        "  FAILED: uninstall failed but the service is no longer installed, so it is NOT installed. Run: {}",
                        commands[1]
                    );
                    done.failures.push(lost_service(&commands[1]));
                } else {
                    let _ = writeln!(
                        err,
                        "  not run: the first command failed; the service is not known to be removed"
                    );
                }
            }
            continue;
        }
        let Some(args) = &fix.then else { continue };
        let _ = writeln!(err, "$ {}", commands[1]);
        let second = runner.run(&fix.program, args, fix.timeout).await;
        if report(err, fix.timeout, &second) {
            let _ = writeln!(
                err,
                "  the service's hub is stopped, not restarted; start it with: {}",
                commands[1].replace("'install'", "'start'")
            );
        } else {
            let _ = writeln!(
                err,
                "  FAILED: the service was uninstalled and the reinstall failed, so it is now NOT installed. Run: {}",
                commands[1]
            );
            done.failures.push(lost_service(&commands[1]));
        }
    }
    done
}
/// Exit status rule: nonzero iff a Fail or Unable result remains.
pub fn unresolved(checks: &[Check]) -> bool {
    checks
        .iter()
        .any(|c| matches!(c.outcome, Outcome::Fail | Outcome::UnableToDetermine))
}
fn summary(label: &str, checks: &[Check]) -> String {
    let t = Totals::of(checks);
    format!(
        "{label}: Pass {} · Fail {} · Warn {} · Unable to determine {}",
        t.pass, t.fail, t.warn, t.unable_to_determine
    )
}
/// The doctor entry point. Without `--fix` this is exactly one read-only
/// observation. With it: observe, run the table's fixes, re-observe, and
/// return the re-check (the stdout array; no new fields).
/// The migration row of the fix table (ADR 0008). Confirm-class: without
/// `--yes` it is printed as skipped; `--dry-run` prints the steps. Doctor
/// stops nothing: a running hub or an installed service blocks it.
fn migration_fix(o: &Options, err: &mut dyn std::io::Write) {
    let (layout, legacy, found) =
        crate::paths::Layout::legacy_found(o.state_dir.clone(), crate::paths::state_dir_env());
    if found.is_empty() {
        return;
    }
    let steps = crate::migrate::steps(&legacy, &layout, &found);
    let heading = "drover doctor --fix --yes (migrate the legacy layout)";
    if o.dry_run {
        for step in &steps {
            let _ = writeln!(err, "would run: {step}");
        }
        return;
    }
    if !o.yes {
        let _ = writeln!(err, "$ {heading}\n  skipped, needs --yes");
        return;
    }
    let _ = writeln!(err, "$ {heading}");
    for step in &steps {
        let _ = writeln!(err, "  {step}");
    }
    if let Some(reason) = crate::migrate::blocker(&legacy, &layout) {
        let _ = writeln!(err, "  skipped, {reason}");
        return;
    }
    match crate::migrate::migrate(&legacy, &layout, &today()) {
        Ok(retired) => {
            let _ = writeln!(
                err,
                "  migrated; the legacy files are kept at {} (never deleted)",
                retired.display()
            );
        }
        Err(error) => {
            let _ = writeln!(err, "  FAILED: {error:#}");
        }
    }
}

/// Today's UTC date as `YYYY-MM-DD`.
fn today() -> String {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400) as i64;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}")
}

pub async fn run<R: FixRunner>(o: Options, runner: &R, err: &mut dyn std::io::Write) -> Vec<Check> {
    let observe = o.clone();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    // The refresh row exists only for an explicit --fix with a state directory.
    // Its state is read lazily, only when the row is about to run.
    let refresh = match (&o.state_dir, o.fix) {
        (Some(_), true) => Some(RefreshContext {
            layout: crate::paths::Layout::resolve(
                o.state_dir.clone(),
                crate::paths::state_dir_env(),
            ),
            drover: std::env::current_exe()
                .ok()
                .and_then(|p| p.to_str().map(str::to_owned))
                .unwrap_or_else(|| "drover".into()),
        }),
        _ => None,
    };
    if o.fix {
        migration_fix(&o, err);
        if o.host.as_deref() != Some("local") {
            if let Some(standing) = standing::Standing::of(&o) {
                standing.fix(o.dry_run, runner, err).await;
            }
        }
    }
    fix_run(
        &o,
        || diagnose(observe.clone()),
        runner,
        home.as_deref(),
        refresh.as_ref(),
        &SystemProbe,
        err,
    )
    .await
}
async fn fix_run<R, D, F, P>(
    o: &Options,
    mut observe: D,
    runner: &R,
    home: Option<&Path>,
    refresh: Option<&RefreshContext>,
    probe: &P,
    err: &mut dyn std::io::Write,
) -> Vec<Check>
where
    P: RefreshProbe,
    R: FixRunner,
    D: FnMut() -> F,
    F: std::future::Future<Output = Vec<Check>>,
{
    let before = observe().await;
    if !o.fix {
        return before;
    }
    if o.host.as_deref() == Some("local") {
        // Remote rows would carry host "local", indistinguishable from this
        // machine's rows; never risk running a local command for them.
        let _ = writeln!(
            err,
            "doctor --fix: --host local is ambiguous with this machine; no fixes were run"
        );
        return before;
    }
    let fixes = plan_with(&before, &o.herdr_bin, home, refresh);
    if fixes.is_empty() {
        let _ = writeln!(err, "doctor --fix: nothing to fix");
    }
    let executed = execute(&fixes, o.yes, o.dry_run, runner, probe, err).await;
    if o.host.is_some() {
        let _ = writeln!(err, "remote fixes not performed");
    }
    if !executed.ran {
        return before;
    }
    let mut after = observe().await;
    after.extend(executed.failures);
    let _ = writeln!(err, "{}", summary("Before", &before));
    let _ = writeln!(err, "{}", summary("After", &after));
    after
}

#[cfg(test)]
mod tests {
    #[test]
    fn layout_checks_parse_the_registry_once() {
        let root = tempfile::tempdir().unwrap();
        let layout = crate::paths::Layout::override_root(root.path());
        std::fs::create_dir_all(&layout.config).unwrap();
        std::fs::write(layout.registry_file(), "").unwrap();
        std::fs::write(layout.config.join(crate::settings::CONFIG_TOML), "").unwrap();
        crate::registry::PARSES.with(|n| n.set(0));
        let checks = layout_checks(Some(root.path()));
        assert_eq!(crate::registry::PARSES.with(|n| n.get()), 1);
        assert!(checks.iter().any(|c| c.check == "registry file"));
        assert!(checks.iter().any(|c| c.check == "configuration files"));
    }
    use super::*;
    #[test]
    fn versions_discard_unrelated_output_and_unknown_formats_stay_unknown() {
        for (output, version) in [
            ("herdr 0.9.5", "0.9.5"),
            ("codex-cli 0.134.0", "0.134.0"),
            ("2.1.334 (Claude Code)", "2.1.334"),
            ("v1.2.3-beta+build", "1.2.3"),
        ] {
            assert_eq!(version_number(output).as_deref(), Some(version));
        }
        let checked = dependency(
            "herdr version",
            Ok("herdr 0.9.5\nUNLABELED_SYNTHETIC_PRIVATE_VALUE".into()),
            "--version",
            "herdr",
        );
        assert!(!checked.detail.contains("UNLABELED"));
        let checked = dependency(
            "herdr version",
            Ok("arbitrary command output".into()),
            "--version",
            "herdr",
        );
        assert_eq!(checked.outcome, Outcome::UnableToDetermine);
        assert!(!checked.ok);
    }
    #[test]
    fn four_outcomes_have_separate_totals_and_conservative_legacy_projection() {
        let checks = [
            Outcome::Pass,
            Outcome::Fail,
            Outcome::Warn,
            Outcome::UnableToDetermine,
        ]
        .into_iter()
        .map(|outcome| {
            result(
                "fixture",
                outcome,
                "bounded reason",
                "synthetic observation",
                None,
            )
        })
        .collect();
        let report = Report::new(checks);
        assert_eq!(
            report.totals,
            Totals {
                pass: 1,
                fail: 1,
                warn: 1,
                unable_to_determine: 1
            }
        );
        assert!(report.checks[0].ok);
        assert!(report.checks[1..].iter().all(|c| !c.ok));
        let json = serde_json::to_value(report).unwrap();
        assert_eq!(json["checks"][3]["outcome"], "unable_to_determine");
    }
    #[test]
    fn dependency_remedies_are_commands_bound_to_the_exact_execution_host() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join("ssh");
        // Owned recorder only: no real SSH, installer, curl or shell pipeline
        // is run on the host named in the displayed command.
        std::fs::write(
            &ssh,
            "#!/bin/sh\nprintf '%s\\n' \"$#\" \"$1\" \"$2\" > \"$REMEDY_ARGS\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let args = dir.path().join("arguments");
        for (program, expected) in [
            ("claude", "curl -fsSL https://claude.ai/install.sh | bash"),
            (
                "codex",
                "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
            ),
            (
                "opencode",
                "curl -fsSL https://opencode.ai/v2/install | bash",
            ),
        ] {
            let check = dependency(
                program,
                Err(anyhow::anyhow!("executable unavailable")),
                "--version",
                program,
            );
            assert_eq!(check.outcome, Outcome::Fail);
            assert!(!check.ok);
            assert_eq!(check.remedy.as_deref(), Some(expected));
            assert!(check.guidance.as_deref().unwrap().contains("captured PATH"));
            // Parse only: never download or execute an installation remedy.
            assert!(std::process::Command::new("/bin/sh")
                .args(["-n", "-c", expected])
                .status()
                .unwrap()
                .success());
            let local = bind(vec![check.clone()], "local", None, None).remove(0);
            assert_eq!(local.remedy.as_deref(), Some(expected));
            let remote = bind(vec![check], "build-host", None, Some("configured-alias")).remove(0);
            assert_eq!(remote.host, "build-host");
            let command = remote.remedy.as_deref().unwrap();
            assert_eq!(command, format!("ssh 'configured-alias' '{expected}'"));
            assert!(std::process::Command::new("/bin/sh")
                .args(["-c", command])
                .env_clear()
                .env("PATH", dir.path())
                .env("REMEDY_ARGS", &args)
                .status()
                .unwrap()
                .success());
            assert_eq!(
                std::fs::read_to_string(&args).unwrap(),
                format!("2\nconfigured-alias\n{expected}\n"),
                "the complete installer pipeline is one remote argument, never a local pipeline"
            );
            assert_eq!(
                remote.guidance, local.guidance,
                "explanations are never SSH commands"
            );
        }
    }
    #[test]
    fn custom_dependency_remedy_preserves_literal_executable_and_never_installs() {
        let program = "/opt/custom tools/herdr's $binary";
        let check = dependency(
            "herdr version",
            Err(anyhow::anyhow!("not found")),
            "--version",
            program,
        );
        let expected = "test -x '/opt/custom tools/herdr'\\''s $binary' && '/opt/custom tools/herdr'\\''s $binary' --version";
        assert_eq!(check.remedy.as_deref(), Some(expected));
        assert!(!check.remedy.as_deref().unwrap().contains("curl"));
        assert!(std::process::Command::new("/bin/sh")
            .args(["-n", "-c", expected])
            .status()
            .unwrap()
            .success());
        let remote = bind(vec![check], "remote", None, Some("configured-alias")).remove(0);
        assert_eq!(
            remote.remedy.as_deref(),
            Some(format!("ssh 'configured-alias' {}", shell_quote(expected)).as_str())
        );
        let default_herdr = dependency(
            "herdr version",
            Err(anyhow::anyhow!("not found")),
            "--version",
            "herdr",
        );
        assert_eq!(
            default_herdr.remedy.as_deref(),
            Some("command -v 'herdr' && 'herdr' --version")
        );
        let unsupported = unavailable("local", None, "Stored target unverified", None);
        assert!(unsupported.checks[0].remedy.is_none());
        assert!(unsupported.checks[0].guidance.is_some());
        let mut old = serde_json::to_value(&unsupported.checks[0]).unwrap();
        old.as_object_mut().unwrap().remove("guidance");
        assert!(serde_json::from_value::<Check>(old)
            .unwrap()
            .guidance
            .is_none());
    }
    #[test]
    fn public_report_omits_oversized_commands_instead_of_clipping_quoted_paths() {
        // Valid path components, total path length well below Unix PATH_MAX.
        let program = format!("/opt/{}/{}'s executable", "a".repeat(200), "b".repeat(200));
        let check = dependency(
            "herdr version",
            Err(anyhow::anyhow!("not found")),
            "--version",
            &program,
        );
        let complete = check.remedy.as_deref().unwrap();
        assert!(complete.chars().count() > 600);
        assert!(std::process::Command::new("/bin/sh")
            .args(["-n", "-c", complete])
            .status()
            .unwrap()
            .success());
        for checks in [
            bind(vec![check.clone()], "local", None, None),
            bind(vec![check], "remote", None, Some("alias")),
        ] {
            let report = Report::new(checks);
            let json = serde_json::to_value(&report).unwrap();
            assert!(
                json["checks"][0]["remedy"].is_null(),
                "never publish a truncated shell command"
            );
            assert!(json["checks"][0]["guidance"]
                .as_str()
                .unwrap()
                .starts_with("Command omitted:"));
            assert_eq!(report.totals.fail, 1);
            assert!(!report.checks[0].ok);
        }
        let boundary = "x".repeat(600);
        let report = Report::new(vec![result(
            "boundary",
            Outcome::Fail,
            "",
            "",
            Some(boundary.clone()),
        )]);
        assert_eq!(report.checks[0].remedy.as_deref(), Some(boundary.as_str()));
    }
    #[test]
    fn unavailable_remote_version_command_preserves_custom_executable_as_one_argument() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join("ssh");
        std::fs::write(
            &ssh,
            "#!/bin/sh\nprintf '%s\\n' \"$#\" \"$1\" \"$2\" > \"$REMEDY_ARGS\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let args = dir.path().join("arguments");
        let program = "/opt/vendor's dir/drover";
        let report = unavailable(
            "stored-host",
            None,
            "unavailable",
            Some(remote_version_remedy("configured-alias", program)),
        );
        let command = report.checks[0].remedy.as_deref().unwrap();
        // The owned SSH recorder never executes its remote command argument.
        assert!(std::process::Command::new("/bin/sh")
            .args(["-c", command])
            .env_clear()
            .env("PATH", dir.path())
            .env("REMEDY_ARGS", &args)
            .status()
            .unwrap()
            .success());
        assert_eq!(
            std::fs::read_to_string(&args).unwrap(),
            "2\nconfigured-alias\n'/opt/vendor'\\''s dir/drover' --version\n"
        );
        let remote_command = shell_quote(program) + " --version";
        assert!(std::process::Command::new("/bin/sh")
            .args(["-n", "-c", &remote_command])
            .status()
            .unwrap()
            .success());
        assert_eq!(report.checks[0].host, "stored-host");
    }
    #[test]
    fn bounded_report_redacts_sensitive_output_without_altering_route_identity() {
        let mut check = result(
            "test",
            Outcome::Fail,
            "version 1\nAuthorization: Bearer SYNTHETIC_CREDENTIAL\nplain safe detail",
            "--version",
            Some("ssh 'token-tools' 'herdr integration status'".into()),
        );
        check.host = "token-tools".into();
        check.detail.push_str(&"x".repeat(5000));
        let report = Report::new(vec![check]);
        let encoded = serde_json::to_string(&report).unwrap();
        assert!(!encoded.contains("SYNTHETIC_CREDENTIAL"));
        assert!(encoded.contains("[sensitive output redacted]"));
        assert_eq!(report.checks[0].host, "token-tools");
        assert!(report.checks[0]
            .remedy
            .as_ref()
            .unwrap()
            .contains("ssh 'token-tools'"));
        assert!(report.checks[0].detail.chars().count() <= 1200);
        let many = Report::new(
            (0..70)
                .map(|_| result("extra", Outcome::Pass, "safe", "metadata", None))
                .collect(),
        );
        assert_eq!(many.checks.len(), 64);
        assert_eq!(many.totals.unable_to_determine, 1);
    }
    #[test]
    fn service_path_discrepancy_uses_only_verified_metadata_in_each_context() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let captured = dir.path().join("captured");
        let invoking = dir.path().join("invoking");
        std::fs::create_dir(&captured).unwrap();
        std::fs::create_dir(&invoking).unwrap();
        let program = invoking.join("claude");
        std::fs::write(&program, "not executed").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let warning = service_path_check(
            "claude",
            captured.to_str().unwrap(),
            invoking.to_str().unwrap(),
            &crate::paths::Layout::standalone(dir.path()),
        );
        assert_eq!(warning.outcome, Outcome::Warn);
        let expected = format!(
            "drover service status{}",
            crate::paths::Layout::standalone(dir.path()).state_dir_args()
        );
        assert_eq!(warning.remedy.as_deref(), Some(expected.as_str()));
        assert!(warning
            .guidance
            .as_deref()
            .unwrap()
            .contains("captured PATH"));
        let remote = bind(
            vec![warning.clone()],
            "selected-host",
            None,
            Some("service-alias"),
        )
        .remove(0);
        assert_eq!(
            remote.remedy.as_deref(),
            Some(format!("ssh 'service-alias' {}", shell_quote(&expected)).as_str())
        );
        assert_eq!(remote.guidance, warning.guidance);
        assert!(!warning.ok);
        assert!(warning.detail.contains("verified executable"));
        assert!(warning.detail.contains("does not prove"));
        let missing = service_path_check(
            "claude",
            captured.to_str().unwrap(),
            captured.to_str().unwrap(),
            &crate::paths::Layout::standalone(dir.path()),
        );
        assert_eq!(missing.outcome, Outcome::Warn);
        assert!(missing.detail.contains("no verified alternative"));
        let available = service_path_check(
            "claude",
            invoking.to_str().unwrap(),
            captured.to_str().unwrap(),
            &crate::paths::Layout::standalone(dir.path()),
        );
        assert_eq!(available.outcome, Outcome::Pass);
        assert_eq!(std::fs::read_to_string(program).unwrap(), "not executed");
    }
    #[tokio::test]
    async fn bounded_probe_timeout_output_limit_and_missing_executable_are_distinct() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str, body: &str| {
            let p = dir.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
            p
        };
        let huge = make("huge", "printf '%065537d' 1");
        let error = output_in(huge.to_str().unwrap(), &[], None)
            .await
            .unwrap_err();
        let observed = probe_failure("limit", error, "--version", None);
        assert_eq!(observed.outcome, Outcome::UnableToDetermine);
        assert!(observed.detail.contains("limit"));
        let slow = make("slow", "exec /bin/sleep 10");
        let start = std::time::Instant::now();
        let error = output_in(slow.to_str().unwrap(), &[], None)
            .await
            .unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(7));
        let observed = probe_failure("timeout", error, "--version", None);
        assert_eq!(observed.outcome, Outcome::UnableToDetermine);
        assert!(!observed.ok);
        let error = output_in(
            dir.path()
                .join("unavailable-named-but-missing")
                .to_str()
                .unwrap(),
            &[],
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(
            probe_failure("missing", error, "--version", None).outcome,
            Outcome::Fail,
            "names do not classify error outcomes"
        );
    }
    #[test]
    fn mcp_probe_requires_matching_ids_and_the_actual_tool_catalog_in_either_order() {
        use serde_json::json;
        let initialize = json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}});
        let catalog = json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"drover_report_status"},{"name":"drover_report_artifact"},{"name":"drover_report_push"},{"name":"drover_ask_question"},{"name":"drover_get_answer"}]}});
        validate_probe_responses(&[initialize.clone(), catalog.clone()]).unwrap();
        validate_probe_responses(&[catalog.clone(), initialize.clone()]).unwrap();
        for bad in [
            json!({"jsonrpc":"2.0","id":2,"result":{"tools":[]}}),
            json!({"jsonrpc":"2.0","id":99,"result":{"tools":[{"name":"drover_report_status"}]}}),
            json!({"jsonrpc":"2.0","id":1,"result":{}}),
        ] {
            assert!(
                validate_probe_responses(&[initialize.clone(), bad]).is_err(),
                "unusable catalog was accepted"
            );
        }
    }
    #[tokio::test]
    async fn invalid_remote_options_report_requested_host_without_any_probe() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("unexpected-probe");
        let executable = dir.path().join("must-not-run");
        std::fs::write(
            &executable,
            format!(
                "#!/bin/sh\nprintf probe >> {}\nexit 93\n",
                shell_quote(marker.to_str().unwrap())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        for (host, remote_drover) in [("-invalid-target", "drover"), ("example", "-bad")] {
            let checks = diagnose(Options {
                herdr_bin: executable.to_str().unwrap().into(),
                herdr_session: "not-selected".into(),
                cli: vec![executable.to_str().unwrap().into()],
                checkout: vec![],
                socket: None,
                run: None,
                host: Some(host.into()),
                ssh_bin: executable.to_str().unwrap().into(),
                remote_drover: remote_drover.into(),
                spoke_socket: None,
                state_dir: None,
                fix: false,
                yes: false,
                dry_run: false,
            })
            .await;
            assert_eq!(
                checks.len(),
                1,
                "invalid remote input must not probe Local prerequisites"
            );
            let row = &checks[0];
            assert_eq!(row.host, host);
            assert!(
                row.target.is_none(),
                "never substitute the standalone Herdr target"
            );
            assert_eq!(row.outcome, Outcome::Fail);
            assert!(!row.ok);
            assert!(row.context.contains("remote configuration validation"));
            assert!(row.method.contains("without executing commands"));
            assert!(row.observed_ms > 0);
            assert!(!marker.exists(), "neither Local executable nor SSH may run");
        }
    }
    #[tokio::test]
    async fn dependency_failures_preserve_causes_without_misdiagnosing_every_cli_integration() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let herdr = dir.path().join("herdr");
        std::fs::write(&herdr,"#!/bin/sh\ncase \"$1\" in --version) exit 7;; integration) exit 9;; *) echo '{\"error\":{\"message\":\"synthetic endpoint outage\"}}' >&2; exit 1;; esac\n").unwrap();
        std::fs::set_permissions(&herdr, std::fs::Permissions::from_mode(0o700)).unwrap();
        let checks = diagnose(Options {
            herdr_bin: herdr.to_str().unwrap().into(),
            herdr_session: "demo".into(),
            cli: vec![dir.path().join("missing-cli").to_str().unwrap().into()],
            checkout: vec![],
            socket: None,
            run: None,
            host: None,
            ssh_bin: "unused".into(),
            remote_drover: "drover".into(),
            spoke_socket: None,
            state_dir: None,
            fix: false,
            yes: false,
            dry_run: false,
        })
        .await;
        let detail = |name: &str| {
            checks
                .iter()
                .find(|c| c.check == name)
                .unwrap()
                .detail
                .as_str()
        };
        assert!(
            detail("herdr version").contains("7"),
            "{}",
            detail("herdr version")
        );
        assert!(
            detail("herdr connection").contains("synthetic endpoint outage"),
            "{}",
            detail("herdr connection")
        );
        assert!(detail("Herdr integration status").contains("9"));
        assert!(
            !checks
                .iter()
                .any(|c| c.check.ends_with("session integration")),
            "failed status command is not proof of a missing CLI integration"
        );
    }

    mod fix {
        use super::*;
        use std::sync::Mutex;

        struct Fake {
            calls: Mutex<Vec<String>>,
            replies: Mutex<Vec<RunResult>>,
        }
        impl Fake {
            fn new(replies: Vec<RunResult>) -> Self {
                Self {
                    calls: Mutex::new(vec![]),
                    replies: Mutex::new(replies),
                }
            }
            fn calls(&self) -> Vec<String> {
                self.calls.lock().unwrap().clone()
            }
        }
        impl FixRunner for Fake {
            fn run(
                &self,
                program: &str,
                args: &[String],
                _timeout: Duration,
            ) -> impl std::future::Future<Output = RunResult> + Send {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("{program} {}", args.join(" ")));
                let mut replies = self.replies.lock().unwrap();
                let reply = if replies.is_empty() {
                    RunResult::Exited {
                        code: Some(0),
                        output: String::new(),
                    }
                } else {
                    replies.remove(0)
                };
                std::future::ready(reply)
            }
        }
        /// Fake service state: a blocker reason, and what the post-failure
        /// re-probe reports. Counts its calls.
        #[derive(Default)]
        struct Probe {
            blocker: Option<String>,
            still_installed: bool,
            blocker_calls: Mutex<usize>,
            installed_calls: Mutex<usize>,
        }
        impl RefreshProbe for Probe {
            fn blocker(
                &self,
                _: &crate::paths::Layout,
            ) -> impl std::future::Future<Output = Option<String>> + Send {
                *self.blocker_calls.lock().unwrap() += 1;
                std::future::ready(self.blocker.clone())
            }
            fn installed(
                &self,
                _: &crate::paths::Layout,
            ) -> impl std::future::Future<Output = bool> + Send {
                *self.installed_calls.lock().unwrap() += 1;
                std::future::ready(self.still_installed)
            }
        }
        fn row(name: &str, outcome: Outcome, host: &str) -> Check {
            let mut c = result(
                name,
                outcome,
                "synthetic",
                "synthetic",
                Some("rm -rf /".into()),
            );
            c.host = host.into();
            c.ok = outcome == Outcome::Pass;
            c
        }
        fn broken(clis: &[&str]) -> Vec<Check> {
            let mut v = vec![row("herdr version", Outcome::Pass, "local")];
            for cli in clis {
                v.push(row(
                    &format!("{cli} session integration"),
                    Outcome::Fail,
                    "local",
                ));
            }
            v
        }
        fn healed() -> Vec<Check> {
            vec![
                row("herdr version", Outcome::Pass, "local"),
                row("claude session integration", Outcome::Pass, "local"),
            ]
        }
        fn options(fix: bool, yes: bool, dry_run: bool, host: Option<&str>) -> Options {
            Options {
                herdr_bin: "herdr".into(),
                herdr_session: "default".into(),
                cli: vec![],
                checkout: vec![],
                socket: None,
                run: None,
                host: host.map(Into::into),
                ssh_bin: "ssh".into(),
                remote_drover: "drover".into(),
                spoke_socket: None,
                state_dir: None,
                fix,
                yes,
                dry_run,
            }
        }
        async fn go(
            o: &Options,
            observations: Vec<Vec<Check>>,
            runner: &Fake,
        ) -> (Vec<Check>, String) {
            go_in(o, observations, runner, None).await
        }
        async fn go_in(
            o: &Options,
            observations: Vec<Vec<Check>>,
            runner: &Fake,
            home: Option<&Path>,
        ) -> (Vec<Check>, String) {
            go_full(o, observations, runner, home, None, &Probe::default()).await
        }
        async fn go_full(
            o: &Options,
            observations: Vec<Vec<Check>>,
            runner: &Fake,
            home: Option<&Path>,
            refresh: Option<&RefreshContext>,
            probe: &Probe,
        ) -> (Vec<Check>, String) {
            let queue = Mutex::new(observations);
            let mut err = Vec::new();
            let checks = fix_run(
                o,
                || {
                    let mut q = queue.lock().unwrap();
                    let next = if q.len() > 1 {
                        q.remove(0)
                    } else {
                        q[0].clone()
                    };
                    std::future::ready(next)
                },
                runner,
                home,
                refresh,
                probe,
                &mut err,
            )
            .await;
            (checks, String::from_utf8(err).unwrap())
        }

        #[test]
        fn table_maps_a_failed_integration_after_a_passing_herdr_version_to_the_install_command() {
            let fixes = plan(&broken(&["claude", "codex"]), "/opt/herdr bin", None);
            assert_eq!(fixes.len(), 2);
            assert_eq!(fixes[0].program, "/opt/herdr bin");
            assert_eq!(fixes[0].args, ["integration", "install", "claude"]);
            assert_eq!(fixes[0].class, FixClass::Auto);
            assert_eq!(fixes[0].host, None);
            assert_eq!(fixes[1].args, ["integration", "install", "codex"]);
            assert_eq!(
                fixes[0].display(),
                "'/opt/herdr bin' 'integration' 'install' 'claude'"
            );
        }
        #[test]
        fn table_ignores_everything_it_has_no_row_for_and_never_reads_remedy() {
            let mut none = vec![];
            // Herdr version not passing: no integration fix.
            let mut c = broken(&["claude"]);
            c[0].outcome = Outcome::Fail;
            none.push(c.clone());
            c[0].outcome = Outcome::UnableToDetermine;
            none.push(c);
            // Integration not failing, wrong check names, custom paths, other failures.
            let mut c = broken(&["claude"]);
            c[1].outcome = Outcome::Warn;
            none.push(c);
            none.push(broken(&["/tmp/custom-cli"]));
            none.push(vec![
                row("herdr version", Outcome::Pass, "local"),
                row("claude version", Outcome::Pass, "local"),
                row("herdr connection", Outcome::Fail, "local"),
                row("Herdr integration status", Outcome::Fail, "local"),
            ]);
            for checks in none {
                assert!(plan(&checks, "herdr", None).is_empty(), "{checks:?}");
            }
            // The remedy "rm -rf /" on every row is never part of a command.
            let fixes = plan(&broken(&["claude"]), "herdr", None);
            assert!(!fixes[0].display().contains("rm"));
        }
        #[test]
        fn table_binds_remote_rows_to_ssh_and_requires_that_hosts_own_version_check() {
            let mut checks = vec![
                row("herdr version", Outcome::Pass, "local"),
                row("herdr version", Outcome::Fail, "dev@box"),
                row("claude session integration", Outcome::Fail, "dev@box"),
            ];
            assert!(plan(&checks, "herdr", None).is_empty());
            checks[1].outcome = Outcome::Pass;
            let fixes = plan(&checks, "herdr", None);
            assert_eq!(fixes.len(), 1);
            assert_eq!(fixes[0].host.as_deref(), Some("dev@box"));
            assert_eq!(
                fixes[0].display(),
                ssh_command("dev@box", "'herdr' 'integration' 'install' 'claude'")
            );
        }
        #[test]
        fn stages_order_herdr_then_installers_then_path_refresh_keeping_row_order() {
            let f = |stage, name: &str| Fix {
                stage,
                class: FixClass::Auto,
                program: name.into(),
                args: vec![],
                host: None,
                timeout: Duration::from_secs(1),
                installed_at: None,
                blocked: None,
                then: None,
                recheck: None,
            };
            let mut fixes = vec![
                f(Stage::PathRefresh, "refresh"),
                f(Stage::VendorInstaller, "install-a"),
                f(Stage::HerdrIntegration, "herdr-a"),
                f(Stage::VendorInstaller, "install-b"),
                f(Stage::HerdrIntegration, "herdr-b"),
            ];
            order(&mut fixes);
            let names: Vec<_> = fixes.iter().map(|f| f.program.as_str()).collect();
            assert_eq!(
                names,
                ["herdr-a", "herdr-b", "install-a", "install-b", "refresh"]
            );
        }
        #[tokio::test]
        async fn fixes_run_in_table_order_and_the_recheck_is_the_stdout_array() {
            let runner = Fake::new(vec![]);
            let o = options(true, false, false, None);
            let (checks, err) = go(&o, vec![broken(&["claude", "codex"]), healed()], &runner).await;
            assert_eq!(
                runner.calls(),
                [
                    "herdr integration install claude",
                    "herdr integration install codex"
                ]
            );
            assert_eq!(
                checks.len(),
                2,
                "stdout is the re-check, not the first pass"
            );
            assert!(
                err.contains("$ 'herdr' 'integration' 'install' 'claude'"),
                "{err}"
            );
            assert!(err.contains("Before"), "{err}");
            assert!(err.contains("After"), "{err}");
        }
        fn missing(clis: &[&str]) -> Vec<Check> {
            let mut v = vec![row("herdr version", Outcome::Pass, "local")];
            for cli in clis {
                v.push(row(&format!("{cli} version"), Outcome::Fail, "local"));
            }
            v
        }
        fn fake_home_with(relative: &[&str]) -> tempfile::TempDir {
            use std::os::unix::fs::PermissionsExt;
            let home = tempfile::tempdir().unwrap();
            for path in relative {
                let full = home.path().join(path);
                std::fs::create_dir_all(full.parent().unwrap()).unwrap();
                std::fs::write(&full, "#!/bin/sh\n").unwrap();
                std::fs::set_permissions(&full, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            home
        }
        #[test]
        fn installer_rows_use_exactly_the_vendor_commands_and_need_yes() {
            let home = fake_home_with(&[]);
            let fixes = plan(
                &missing(&["claude", "codex", "opencode"]),
                "herdr",
                Some(home.path()),
            );
            assert_eq!(fixes.len(), 3);
            for (fix, vendor, command) in [
                (
                    &fixes[0],
                    "claude",
                    "curl -fsSL https://claude.ai/install.sh | bash",
                ),
                (
                    &fixes[1],
                    "codex",
                    "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
                ),
                (
                    &fixes[2],
                    "opencode",
                    "curl -fsSL https://opencode.ai/v2/install | bash",
                ),
            ] {
                assert_eq!(fix.stage, Stage::VendorInstaller, "{vendor}");
                assert_eq!(fix.class, FixClass::Confirm, "{vendor}");
                assert_eq!(fix.host, None);
                assert_eq!(fix.installed_at, None);
                assert_eq!(fix.program, "bash");
                assert_eq!(fix.args, ["-c", &format!("set -o pipefail; {command}")]);
                assert_eq!(installer(vendor), Some(command));
            }
        }
        #[test]
        fn probe_missing_still_plans_the_installer_and_probe_found_skips_it() {
            let home = fake_home_with(&[".local/bin/claude", ".opencode/bin/opencode"]);
            let fixes = plan(
                &missing(&["claude", "codex", "opencode"]),
                "herdr",
                Some(home.path()),
            );
            assert_eq!(
                fixes[0].installed_at,
                Some(home.path().join(".local/bin/claude"))
            );
            assert_eq!(fixes[1].installed_at, None, "codex is not installed");
            assert_eq!(
                fixes[2].installed_at,
                Some(home.path().join(".opencode/bin/opencode"))
            );
        }
        #[test]
        fn a_non_executable_file_or_a_directory_is_not_an_install() {
            let home = fake_home_with(&[]);
            std::fs::create_dir_all(home.path().join(".local/bin")).unwrap();
            std::fs::write(home.path().join(".local/bin/claude"), "x").unwrap();
            std::fs::create_dir_all(home.path().join(".opencode/bin/opencode")).unwrap();
            let fixes = plan(
                &missing(&["claude", "opencode"]),
                "herdr",
                Some(home.path()),
            );
            assert!(fixes.iter().all(|f| f.installed_at.is_none()));
        }
        #[test]
        fn installers_only_for_failed_vendor_version_checks_never_for_herdr_custom_paths_or_unable()
        {
            let mut unable = missing(&["claude"]);
            unable[1].outcome = Outcome::UnableToDetermine;
            let mut passing = missing(&["claude"]);
            passing[1].outcome = Outcome::Pass;
            for checks in [
                unable,
                passing,
                vec![row("herdr version", Outcome::Fail, "local")],
                vec![row("/opt/custom/claude version", Outcome::Fail, "local")],
                vec![row("claude authentication", Outcome::Fail, "local")],
            ] {
                assert!(plan(&checks, "herdr", None).is_empty(), "{checks:?}");
            }
            // The installer does not depend on Herdr passing: it feeds later checks.
            let only = vec![row("claude version", Outcome::Fail, "local")];
            assert_eq!(plan(&only, "herdr", None).len(), 1);
        }
        #[test]
        fn remote_installer_rows_are_bound_to_ssh_and_never_probe_this_homes_locations() {
            let home = fake_home_with(&[".local/bin/claude"]);
            let mut checks = missing(&["claude"]);
            for c in &mut checks {
                c.host = "dev@box".into();
            }
            let fixes = plan(&checks, "herdr", Some(home.path()));
            assert_eq!(fixes.len(), 1);
            assert_eq!(fixes[0].host.as_deref(), Some("dev@box"));
            assert_eq!(fixes[0].installed_at, None);
            assert!(fixes[0].display().starts_with("ssh 'dev@box' "));
        }
        #[test]
        fn installers_run_after_herdr_integration() {
            let mut checks = missing(&["claude"]);
            checks.extend(broken(&["codex"]).into_iter().skip(1));
            let fixes = plan(&checks, "herdr", None);
            assert_eq!(fixes[0].stage, Stage::HerdrIntegration);
            assert_eq!(fixes[1].stage, Stage::VendorInstaller);
        }
        #[tokio::test]
        async fn without_yes_an_installer_is_skipped_with_its_command_and_never_run() {
            let runner = Fake::new(vec![]);
            let home = fake_home_with(&[]);
            let o = options(true, false, false, None);
            let (checks, err) =
                go_in(&o, vec![missing(&["claude"])], &runner, Some(home.path())).await;
            assert!(runner.calls().is_empty());
            assert!(err.contains("skipped, needs --yes"), "{err}");
            assert!(err.contains("https://claude.ai/install.sh"), "{err}");
            assert_eq!(
                checks[1].outcome,
                Outcome::Fail,
                "no re-check when nothing ran"
            );
        }
        #[tokio::test]
        async fn with_yes_a_missing_cli_runs_the_installer_and_rechecks() {
            let runner = Fake::new(vec![]);
            let home = fake_home_with(&[]);
            let o = options(true, true, false, None);
            let mut after = missing(&["claude"]);
            after[1].outcome = Outcome::Pass;
            let (checks, err) = go_in(
                &o,
                vec![missing(&["claude"]), after],
                &runner,
                Some(home.path()),
            )
            .await;
            assert_eq!(
                runner.calls(),
                ["bash -c set -o pipefail; curl -fsSL https://claude.ai/install.sh | bash"]
            );
            assert_eq!(checks[1].outcome, Outcome::Pass, "{err}");
            assert!(err.contains("Before") && err.contains("After"), "{err}");
        }
        #[tokio::test]
        async fn a_cli_found_at_an_install_location_reports_not_on_path_and_never_installs() {
            let runner = Fake::new(vec![]);
            let home = fake_home_with(&[".local/bin/claude"]);
            for yes in [false, true] {
                let o = options(true, yes, false, None);
                let (checks, err) =
                    go_in(&o, vec![missing(&["claude"])], &runner, Some(home.path())).await;
                assert!(runner.calls().is_empty(), "{err}");
                assert!(err.contains("installed but not on PATH"), "{err}");
                assert!(
                    err.contains(&home.path().join(".local/bin/claude").display().to_string()),
                    "{err}"
                );
                assert!(!err.contains("skipped, needs --yes"), "{err}");
                assert_eq!(checks[1].outcome, Outcome::Fail);
            }
            let o = options(true, true, true, None);
            let (_, err) = go_in(&o, vec![missing(&["claude"])], &runner, Some(home.path())).await;
            assert!(err.contains("installed but not on PATH"), "{err}");
            assert!(!err.contains("would run"), "{err}");
        }
        #[tokio::test]
        async fn a_failed_installer_is_reported_and_does_not_stop_later_fixes() {
            let runner = Fake::new(vec![
                RunResult::Exited {
                    code: Some(22),
                    output: "curl: (22) 404".into(),
                },
                RunResult::TimedOut,
            ]);
            let home = fake_home_with(&[]);
            let o = options(true, true, false, None);
            let (checks, err) = go_in(
                &o,
                vec![missing(&["claude", "codex", "opencode"])],
                &runner,
                Some(home.path()),
            )
            .await;
            assert_eq!(runner.calls().len(), 3, "{err}");
            assert!(err.contains("failed (exit 22)"), "{err}");
            assert!(err.contains("curl: (22) 404"), "{err}");
            assert!(err.contains("timed out after 300s"), "{err}");
            assert_eq!(
                checks[1].outcome,
                Outcome::Fail,
                "still failing on the re-check"
            );
        }
        #[test]
        fn an_unset_empty_or_relative_home_blocks_local_installer_rows() {
            for home in [None, Some(Path::new("")), Some(Path::new("relative/dir"))] {
                let fixes = plan(&missing(&["claude"]), "herdr", home);
                assert_eq!(fixes.len(), 1, "{home:?}");
                assert_eq!(fixes[0].installed_at, None);
                assert!(fixes[0].blocked.is_some(), "{home:?}");
            }
            let home = fake_home_with(&[]);
            assert!(plan(&missing(&["claude"]), "herdr", Some(home.path()))[0]
                .blocked
                .is_none());
            // Remote rows never use this machine's HOME.
            let mut remote = missing(&["claude"]);
            for c in &mut remote {
                c.host = "dev@box".into();
            }
            assert!(plan(&remote, "herdr", None)[0].blocked.is_none());
        }
        #[tokio::test]
        async fn a_blocked_installer_is_skipped_even_with_yes_and_never_run() {
            let runner = Fake::new(vec![]);
            for home in [None, Some(Path::new("")), Some(Path::new("relative"))] {
                for (yes, dry) in [(false, false), (true, false), (true, true)] {
                    let o = options(true, yes, dry, None);
                    let (checks, err) = go_in(&o, vec![missing(&["claude"])], &runner, home).await;
                    assert!(runner.calls().is_empty(), "{err}");
                    assert!(
                        err.contains(
                            "skipped, cannot probe install locations: HOME is not an absolute path"
                        ),
                        "{err}"
                    );
                    assert!(
                        !err.contains("needs --yes") && !err.contains("would run"),
                        "{err}"
                    );
                    assert_eq!(checks[1].outcome, Outcome::Fail);
                }
            }
        }
        /// The real producer's Warn, so rewording its detail breaks these tests.
        fn service_warn(program: &str, resolves: bool) -> Check {
            let dir = tempfile::tempdir().unwrap();
            let invoking = if resolves {
                use std::os::unix::fs::PermissionsExt;
                let exe = dir.path().join(program);
                std::fs::write(&exe, "#!/bin/sh\n").unwrap();
                std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
                dir.path().to_string_lossy().into_owned()
            } else {
                String::new()
            };
            let mut c = service_path_check(
                program,
                "",
                &invoking,
                &crate::paths::Layout::standalone("/state dir"),
            );
            assert_eq!(c.outcome, Outcome::Warn);
            c.host = "local".into();
            c
        }
        fn refresh_context() -> RefreshContext {
            RefreshContext {
                layout: crate::paths::Layout::standalone("/state dir"),
                drover: "/bin/drover".into(),
            }
        }
        #[test]
        fn path_refresh_row_exists_only_when_the_invoking_path_resolves_the_program() {
            let context = refresh_context();
            let plan_for = |checks: Vec<Check>| plan_with(&checks, "herdr", None, Some(&context));
            // Resolves: one Confirm row, uninstall then install, as argv.
            let fixes = plan_for(vec![
                service_warn("claude", true),
                service_warn("codex", true),
            ]);
            assert_eq!(fixes.len(), 1, "one refresh however many programs warn");
            assert_eq!(fixes[0].stage, Stage::PathRefresh);
            assert_eq!(fixes[0].class, FixClass::Confirm);
            assert_eq!(fixes[0].program, "/bin/drover");
            assert_eq!(
                fixes[0].args,
                ["service", "uninstall", "--state-dir", "/state dir"]
            );
            assert_eq!(
                fixes[0].then.as_deref().unwrap(),
                ["service", "install", "--state-dir", "/state dir"]
            );
            assert_eq!(
                fixes[0].commands(),
                [
                    "'/bin/drover' 'service' 'uninstall' '--state-dir' '/state dir'",
                    "'/bin/drover' 'service' 'install' '--state-dir' '/state dir'"
                ]
            );
            // Does not resolve, passing, failing, remote, or no context: no row.
            assert!(plan_for(vec![service_warn("claude", false)]).is_empty());
            let mut pass = service_warn("claude", true);
            pass.outcome = Outcome::Pass;
            assert!(plan_for(vec![pass]).is_empty());
            let mut fail = service_warn("claude", true);
            fail.outcome = Outcome::Fail;
            assert!(plan_for(vec![fail]).is_empty());
            let mut remote = service_warn("claude", true);
            remote.host = "dev@box".into();
            assert!(plan_for(vec![remote]).is_empty());
            assert!(plan(&[service_warn("claude", true)], "herdr", None).is_empty());
            // It runs after the installers.
            let mut checks = missing(&["claude"]);
            checks.push(service_warn("claude", true));
            let stages: Vec<_> = plan_with(&checks, "herdr", None, Some(&context))
                .iter()
                .map(|f| f.stage)
                .collect();
            assert_eq!(stages, [Stage::VendorInstaller, Stage::PathRefresh]);
        }
        fn refresh_options(yes: bool, dry_run: bool) -> Options {
            let mut o = options(true, yes, dry_run, None);
            o.state_dir = Some(PathBuf::from("/state dir"));
            o
        }
        fn warned() -> Vec<Vec<Check>> {
            vec![vec![service_warn("claude", true)], vec![]]
        }
        #[tokio::test]
        async fn path_refresh_needs_yes_prints_both_commands_first_and_runs_in_order() {
            let context = refresh_context();
            let runner = Fake::new(vec![]);
            let probe = Probe::default();
            // No --yes: both printed, nothing runs, no state is read.
            let (_, err) = go_full(
                &refresh_options(false, false),
                warned(),
                &runner,
                None,
                Some(&context),
                &probe,
            )
            .await;
            assert!(runner.calls().is_empty(), "{err}");
            assert!(err.contains("service' 'uninstall'") && err.contains("service' 'install'"));
            assert!(err.contains("skipped, needs --yes"), "{err}");
            // --dry-run: would run, both; no state is read.
            let (_, err) = go_full(
                &refresh_options(true, true),
                warned(),
                &runner,
                None,
                Some(&context),
                &probe,
            )
            .await;
            assert!(runner.calls().is_empty(), "{err}");
            assert_eq!(err.matches("would run: ").count(), 2, "{err}");
            assert_eq!(
                *probe.blocker_calls.lock().unwrap(),
                0,
                "lazy: only when it will run"
            );
            // --yes: uninstall then install, both shown before either result.
            let (checks, err) = go_full(
                &refresh_options(true, false),
                warned(),
                &runner,
                None,
                Some(&context),
                &probe,
            )
            .await;
            assert_eq!(
                runner.calls(),
                [
                    "/bin/drover service uninstall --state-dir /state dir",
                    "/bin/drover service install --state-dir /state dir"
                ]
            );
            let first_result = err.find("  ok").unwrap();
            assert!(err[..first_result].contains("'uninstall'"), "{err}");
            assert!(err[..first_result].contains("'install'"), "{err}");
            assert!(err.contains("stopped, not restarted"), "{err}");
            assert!(
                err.contains("'service' 'start' '--state-dir' '/state dir'"),
                "{err}"
            );
            assert!(!unresolved(&checks), "{checks:?}");
        }
        #[tokio::test]
        async fn a_fix_run_with_no_refresh_row_never_reads_service_state() {
            let context = refresh_context();
            let runner = Fake::new(vec![]);
            let probe = Probe::default();
            let _ = go_full(
                &refresh_options(true, false),
                vec![broken(&["claude"]), healed()],
                &runner,
                None,
                Some(&context),
                &probe,
            )
            .await;
            assert_eq!(*probe.blocker_calls.lock().unwrap(), 0);
            assert_eq!(*probe.installed_calls.lock().unwrap(), 0);
        }
        #[tokio::test]
        async fn path_refresh_skips_with_the_reason_and_runs_nothing_even_with_yes() {
            let context = refresh_context();
            let probe = Probe {
                blocker: Some(
                    "selected state is held by a hub outside its installed service; stop it explicitly first"
                        .into(),
                ),
                ..Probe::default()
            };
            let runner = Fake::new(vec![]);
            let (_, err) = go_full(
                &refresh_options(true, false),
                vec![vec![service_warn("claude", true)]],
                &runner,
                None,
                Some(&context),
                &probe,
            )
            .await;
            assert!(runner.calls().is_empty(), "{err}");
            assert!(
                err.contains("skipped, selected state is held by a hub outside"),
                "{err}"
            );
            assert!(!err.contains("needs --yes"), "{err}");
        }
        fn exit(code: i32, output: &str) -> RunResult {
            RunResult::Exited {
                code: Some(code),
                output: output.into(),
            }
        }
        #[tokio::test]
        async fn the_system_probe_calls_only_a_verifiably_absent_installation_gone() {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let layout = crate::paths::Layout::standalone(dir.path());
            // No manifest: verifiably not installed.
            assert!(!SystemProbe.installed(&layout).await);
            // A manifest that cannot be verified is not known to be gone.
            let manifest = dir.path().join("service.json");
            std::fs::write(&manifest, "not json").unwrap();
            std::fs::set_permissions(&manifest, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert!(
                crate::service::installation(&layout).is_err(),
                "the fixture must be unverifiable, not absent"
            );
            assert!(SystemProbe.installed(&layout).await);
        }
        #[tokio::test]
        async fn a_failed_uninstall_that_left_the_service_installed_stops_before_install() {
            let context = refresh_context();
            let probe = Probe {
                still_installed: true,
                ..Probe::default()
            };
            let runner = Fake::new(vec![exit(1, "native error")]);
            let (checks, err) = go_full(
                &refresh_options(true, false),
                warned(),
                &runner,
                None,
                Some(&context),
                &probe,
            )
            .await;
            assert_eq!(runner.calls().len(), 1, "{err}");
            assert_eq!(*probe.installed_calls.lock().unwrap(), 1);
            assert!(err.contains("failed (exit 1)"), "{err}");
            assert!(err.contains("not known to be removed"), "{err}");
            assert!(!err.contains("is still installed"), "{err}");
            assert!(!err.contains("FAILED"), "{err}");
            assert!(checks.iter().all(|c| c.check != "service PATH refresh"));
        }
        #[tokio::test]
        async fn a_failed_or_timed_out_uninstall_that_removed_the_service_is_loud_and_nonzero() {
            let context = refresh_context();
            for reply in [exit(1, "bootout error"), RunResult::TimedOut] {
                let probe = Probe::default(); // the unit is gone
                let runner = Fake::new(vec![reply]);
                let (checks, err) = go_full(
                    &refresh_options(true, false),
                    vec![
                        vec![service_warn("claude", true)],
                        vec![row("service environment", Outcome::Pass, "local")],
                    ],
                    &runner,
                    None,
                    Some(&context),
                    &probe,
                )
                .await;
                assert_eq!(runner.calls().len(), 1, "install is not attempted: {err}");
                assert!(err.contains("FAILED"), "{err}");
                assert!(err.contains("no longer installed"), "{err}");
                let lost = checks
                    .iter()
                    .find(|c| c.check == "service PATH refresh")
                    .unwrap();
                assert_eq!(lost.outcome, Outcome::Fail);
                assert!(lost.remedy.as_deref().unwrap().contains("'install'"));
                assert!(unresolved(&checks), "exit must be nonzero");
            }
        }
        #[tokio::test]
        async fn a_failed_install_after_uninstall_is_loud_and_keeps_the_exit_nonzero() {
            let context = refresh_context();
            let runner = Fake::new(vec![exit(0, ""), exit(1, "unit exists")]);
            let (checks, err) = go_full(
                &refresh_options(true, false),
                vec![
                    vec![service_warn("claude", true)],
                    vec![row("service environment", Outcome::Pass, "local")],
                ],
                &runner,
                None,
                Some(&context),
                &Probe::default(),
            )
            .await;
            assert_eq!(runner.calls().len(), 2, "{err}");
            assert!(err.contains("FAILED"), "{err}");
            assert!(err.contains("NOT installed"), "{err}");
            assert!(err.contains("unit exists"), "{err}");
            let lost = checks
                .iter()
                .find(|c| c.check == "service PATH refresh")
                .unwrap();
            assert_eq!(lost.outcome, Outcome::Fail);
            assert_eq!(
                lost.remedy.as_deref(),
                Some("'/bin/drover' 'service' 'install' '--state-dir' '/state dir'")
            );
            assert!(unresolved(&checks), "exit must be nonzero");
        }
        #[test]
        fn installer_timeout_is_bounded_and_longer_than_a_herdr_fix() {
            let fixes = plan(&missing(&["claude"]), "herdr", None);
            assert_eq!(fixes[0].timeout, Duration::from_secs(300));
        }
        #[tokio::test]
        async fn the_system_runner_times_out_a_hung_installer_pipeline_and_kills_its_group() {
            let reply = SystemRunner
                .run(
                    "bash",
                    &["-c".into(), "set -o pipefail; sleep 30 | cat".into()],
                    Duration::from_millis(200),
                )
                .await;
            assert!(matches!(reply, RunResult::TimedOut), "{reply:?}");
        }
        #[tokio::test]
        async fn pipefail_makes_a_failed_download_a_failed_installer() {
            let reply = SystemRunner
                .run(
                    "bash",
                    &["-c".into(), "set -o pipefail; false | cat".into()],
                    Duration::from_secs(10),
                )
                .await;
            assert!(
                matches!(reply, RunResult::Exited { code: Some(1), .. }),
                "{reply:?}"
            );
        }
        #[tokio::test]
        async fn a_failed_or_timed_out_fix_does_not_stop_the_rest() {
            let runner = Fake::new(vec![
                RunResult::TimedOut,
                RunResult::Exited {
                    code: Some(3),
                    output: "boom".into(),
                },
                RunResult::SpawnFailed("no such file".into()),
            ]);
            let o = options(true, false, false, None);
            let (_, err) = go(
                &o,
                vec![
                    broken(&["claude", "codex", "opencode"]),
                    broken(&["claude"]),
                ],
                &runner,
            )
            .await;
            assert_eq!(runner.calls().len(), 3, "{err}");
            assert!(err.contains("timed out"), "{err}");
            assert!(err.contains("failed (exit 3)"), "{err}");
            assert!(err.contains("boom"), "{err}");
            assert!(err.contains("could not start"), "{err}");
        }
        #[tokio::test]
        async fn dry_run_prints_commands_runs_nothing_and_observes_once() {
            let runner = Fake::new(vec![]);
            let o = options(true, true, true, None);
            let (checks, err) = go(&o, vec![broken(&["claude"]), healed()], &runner).await;
            assert!(runner.calls().is_empty());
            assert!(err.contains("would run"), "{err}");
            assert!(err.contains("'integration' 'install' 'claude'"), "{err}");
            assert_eq!(checks.len(), 2);
            assert_eq!(checks[1].outcome, Outcome::Fail, "no re-check on a dry run");
        }
        #[tokio::test]
        async fn confirm_class_fixes_need_yes_and_never_prompt() {
            let fix = Fix {
                stage: Stage::VendorInstaller,
                class: FixClass::Confirm,
                program: "installer".into(),
                args: vec!["--go".into()],
                host: None,
                timeout: Duration::from_secs(1),
                installed_at: None,
                blocked: None,
                then: None,
                recheck: None,
            };
            let runner = Fake::new(vec![]);
            let mut err = Vec::new();
            let ran = execute(
                std::slice::from_ref(&fix),
                false,
                false,
                &runner,
                &Probe::default(),
                &mut err,
            )
            .await
            .ran;
            assert!(!ran);
            assert!(runner.calls().is_empty());
            let text = String::from_utf8(err).unwrap();
            assert!(text.contains("skipped, needs --yes"), "{text}");
            let mut err = Vec::new();
            let ran = execute(&[fix], true, false, &runner, &Probe::default(), &mut err)
                .await
                .ran;
            assert!(ran);
            assert_eq!(runner.calls(), ["installer --go"]);
        }
        #[tokio::test]
        async fn without_fix_or_with_nothing_to_fix_nothing_runs_and_one_observation_is_made() {
            let runner = Fake::new(vec![]);
            let o = options(false, false, false, None);
            let (_, err) = go(&o, vec![broken(&["claude"])], &runner).await;
            assert!(runner.calls().is_empty() && err.is_empty(), "{err}");
            let o = options(true, false, false, None);
            let (_, err) = go(&o, vec![healed()], &runner).await;
            assert!(runner.calls().is_empty());
            assert!(err.contains("nothing to fix"), "{err}");
        }
        #[tokio::test]
        async fn remote_fixes_print_bound_ssh_commands_and_are_not_performed() {
            let runner = Fake::new(vec![]);
            let o = options(true, true, false, Some("dev@box"));
            let checks = vec![
                row("herdr version", Outcome::Pass, "dev@box"),
                row("claude session integration", Outcome::Fail, "dev@box"),
            ];
            let (_, err) = go(&o, vec![checks], &runner).await;
            assert!(runner.calls().is_empty());
            assert!(err.contains("ssh 'dev@box'"), "{err}");
            assert!(err.contains("remote fixes not performed"), "{err}");
        }
        #[test]
        fn exit_status_is_nonzero_only_for_fail_or_unable() {
            let of = |o| vec![row("x", o, "local")];
            assert!(unresolved(&of(Outcome::Fail)));
            assert!(unresolved(&of(Outcome::UnableToDetermine)));
            assert!(!unresolved(&of(Outcome::Warn)));
            assert!(!unresolved(&of(Outcome::Pass)));
            assert!(!unresolved(&[]));
        }
        #[tokio::test]
        async fn the_system_runner_kills_a_fix_that_exceeds_its_timeout() {
            let started = std::time::Instant::now();
            let reply = SystemRunner
                .run("sleep", &["30".into()], Duration::from_millis(200))
                .await;
            assert!(matches!(reply, RunResult::TimedOut));
            assert!(started.elapsed() < Duration::from_secs(10));
            let reply = SystemRunner
                .run("/nonexistent/drover-fix", &[], Duration::from_secs(1))
                .await;
            assert!(matches!(reply, RunResult::SpawnFailed(_)));
            let reply = SystemRunner
                .run(
                    "sh",
                    &["-c".into(), "echo out; echo err >&2; exit 4".into()],
                    Duration::from_secs(5),
                )
                .await;
            match reply {
                RunResult::Exited { code, output } => {
                    assert_eq!(code, Some(4));
                    assert!(output.contains("out") && output.contains("err"));
                }
                other => panic!("{other:?}"),
            }
        }

        #[tokio::test]
        async fn a_remote_target_named_local_is_never_mistaken_for_the_local_host() {
            let runner = Fake::new(vec![]);
            let o = options(true, true, false, Some("local"));
            let (_, err) = go(&o, vec![broken(&["claude"])], &runner).await;
            assert!(runner.calls().is_empty(), "no local command may run: {err}");
            assert!(err.contains("ambiguous"), "{err}");
        }
        #[tokio::test]
        async fn a_timed_out_fix_kills_its_whole_process_group_and_output_is_capped() {
            let dir = tempfile::tempdir().unwrap();
            let pidfile = dir.path().join("pid");
            let script = format!(
                "sleep 30 & echo $! > {}; wait",
                shell_quote(pidfile.to_str().unwrap())
            );
            // The fix's timeout is long enough that it cannot fire before the
            // grandchild has written its pid; we wait for the pidfile first.
            let runner = tokio::spawn(async move {
                SystemRunner
                    .run("sh", &["-c".into(), script], Duration::from_secs(3))
                    .await
            });
            let mut text = String::new();
            for _ in 0..100 {
                text = std::fs::read_to_string(&pidfile).unwrap_or_default();
                if text.trim().parse::<i32>().is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let pid: i32 = text.trim().parse().expect("fix never wrote its pidfile");
            let reply = runner.await.unwrap();
            assert!(matches!(reply, RunResult::TimedOut));
            let mut gone = false;
            for _ in 0..100 {
                // Gone means no such process or a zombie awaiting reaping
                // (kill(pid, 0) still succeeds on a zombie).
                let stat = std::process::Command::new("ps")
                    .args(["-o", "stat=", "-p", &pid.to_string()])
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .unwrap_or_default();
                if stat.is_empty() || stat.starts_with('Z') {
                    gone = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(gone, "grandchild {pid} survived the timeout");
            let reply = SystemRunner
                .run(
                    "sh",
                    &["-c".into(), "head -c 1000000 /dev/zero | tr '\\0' x".into()],
                    Duration::from_secs(10),
                )
                .await;
            match reply {
                RunResult::Exited { code, output } => {
                    assert_eq!(code, Some(0));
                    assert!(output.len() <= 16 * 1024, "{}", output.len());
                }
                other => panic!("{other:?}"),
            }
        }
        #[test]
        fn flags_parse_and_yes_or_dry_run_require_fix() {
            use clap::Parser;
            #[derive(Parser)]
            struct W {
                #[command(flatten)]
                o: Options,
            }
            let w = W::try_parse_from(["t", "--fix", "--yes", "--dry-run"]).unwrap();
            assert!(w.o.fix && w.o.yes && w.o.dry_run);
            assert!(W::try_parse_from(["t", "--yes"]).is_err());
            assert!(W::try_parse_from(["t", "--dry-run"]).is_err());
            assert!(!W::try_parse_from(["t"]).unwrap().o.fix);
        }
    }
}
