//! CLI-owned authentication observations and explicit launch admission.
//! Raw CLI output and account/credential fields never cross this module.
use crate::herdr::HerdrTarget;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};

const FRESH_MS: u64 = 240_000;
const MAX_ENTRIES: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Selection {
    pub cli: String,
    pub cwd: String,
    pub model: Option<String>,
    /// Resume retains its process-attested absolute executable and arguments.
    pub executable: Option<String>,
    #[serde(default)]
    pub executable_image: Option<crate::process_identity::ImageIdentity>,
    pub arguments: Vec<String>,
}
/// The most bytes of `Observation::context` the hub accepts from a spoke.
pub const MAX_CONTEXT_BYTES: usize = 1200;
/// The most bytes of `Observation::reason` the hub accepts from a spoke.
pub const MAX_REASON_BYTES: usize = 1200;
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    SignedIn,
    SignedOut,
    Missing,
    UnableToDetermine,
    Unsupported,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Observation {
    pub status: Status,
    pub cli: String,
    pub host: String,
    pub target: HerdrTarget,
    pub context: String,
    /// Opaque identity, never a digest of credentials exposed to the owner.
    pub context_id: String,
    pub executable: Option<String>,
    pub observed_ms: u64,
    pub method: String,
    pub reason: String,
    pub login_command: String,
    pub alternative: bool,
    /// The installed CLI's numeric version; `None` when it was not read or the
    /// spoke predates the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}
/// Whether the installed CLI can run Drover's adapter for it. Separate from
/// authentication: a signed-in CLI may still be incompatible.
enum Compatibility {
    Supported,
    Newer,
    TooOld,
    Unknown,
}
impl Observation {
    fn opencode_compatibility(&self) -> Compatibility {
        let major = self
            .version
            .as_deref()
            .and_then(|v| v.split('.').next()?.parse::<u64>().ok());
        match major {
            Some(major) if major < crate::mcp::OPENCODE_ADAPTER_MAJOR => Compatibility::TooOld,
            Some(major) if major > crate::mcp::OPENCODE_ADAPTER_MAJOR => Compatibility::Newer,
            Some(_) => Compatibility::Supported,
            None => Compatibility::Unknown,
        }
    }
    fn requirement(&self) -> String {
        format!(
            "Drover's v2 TUI adapter requires OpenCode {}.x as the `opencode` executable; an `opencode2` command is not used",
            crate::mcp::OPENCODE_ADAPTER_MAJOR
        )
    }
    fn installed(&self) -> String {
        format!(
            "OpenCode {} at {}",
            self.version.as_deref().unwrap_or("(unknown version)"),
            self.executable.as_deref().unwrap_or("an unresolved path")
        )
    }
    /// Why launch must be refused. An executable found outside the selected PATH
    /// is not refused: the native pane may resolve a different `opencode`.
    pub fn launch_incompatibility(&self) -> Option<String> {
        (self.cli == "opencode"
            && !self.alternative
            && matches!(self.opencode_compatibility(), Compatibility::TooOld))
        .then(|| {
            format!(
                "{} cannot run here. {}. Nothing launched",
                self.installed(),
                self.requirement()
            )
        })
    }
    pub fn compatibility_check(&self) -> Option<crate::doctor::Check> {
        use crate::doctor::Outcome;
        // A missing CLI is already reported by its version and authentication rows.
        if self.cli != "opencode" || self.status == Status::Missing {
            return None;
        }
        let (outcome, finding) = match self.opencode_compatibility() {
            Compatibility::Supported => (Outcome::Pass, "is supported"),
            Compatibility::TooOld if self.alternative => (
                Outcome::Warn,
                "is incompatible, but was found outside the selected PATH",
            ),
            Compatibility::TooOld => (Outcome::Fail, "is incompatible; launch is refused"),
            Compatibility::Newer => (Outcome::Warn, "is a newer major that is not verified"),
            Compatibility::Unknown => (Outcome::UnableToDetermine, "has no readable version"),
        };
        Some(crate::doctor::Check {
            check: "opencode compatibility".into(),
            outcome,
            ok: outcome == Outcome::Pass,
            detail: format!("{} {finding}. {}", self.installed(), self.requirement()),
            remedy: None,
            guidance: None,
            host: self.host.clone(),
            target: Some(self.target.clone()),
            context: self.context.clone(),
            method: "CLI --version against the adapter's required major".into(),
            observed_ms: self.observed_ms,
        })
    }

    pub fn blocks(&self) -> bool {
        matches!(
            self.status,
            Status::Missing | Status::SignedOut | Status::Unsupported
        )
    }
    pub fn fresh(&self, now: u64) -> bool {
        now >= self.observed_ms && now - self.observed_ms < FRESH_MS
    }
    /// The selected CLI-owned preflight is an admission constraint. Genuine
    /// scope mismatches are already Unable in Cache; a definitive negative from
    /// this selected probe must never become a bypass warning. A positive result
    /// stays positive: the owner trusts a signed-in CLI to be signed in in its
    /// pane, so it is not turned into a warning.
    pub fn for_native_launch(mut self) -> Self {
        if self.status == Status::SignedOut {
            self.reason.push_str(". This definitive result in the selected probe context blocks launch; the native pane environment/profile is not established.");
        }
        self
    }
    pub fn diagnostic_check(&self) -> crate::doctor::Check {
        let outcome = match self.status {
            Status::SignedIn if !self.alternative => crate::doctor::Outcome::Pass,
            Status::SignedIn => crate::doctor::Outcome::Warn,
            Status::SignedOut | Status::Missing => crate::doctor::Outcome::Fail,
            Status::UnableToDetermine | Status::Unsupported => {
                crate::doctor::Outcome::UnableToDetermine
            }
        };
        // A CLI that is not installed cannot be logged in: point at its installer.
        let installer = (self.status == Status::Missing)
            .then(|| crate::doctor::installer(&self.cli))
            .flatten();
        let (remedy, guidance) = match installer {
            Some(command) => (Some(command.to_string()), format!("The CLI is not installed or not executable on this host. Check the execution PATH first (it may be installed but not on PATH), then install it with the vendor installer, which requires curl and the indicated shell, and Re-check.{} Login is a separate step you run yourself; CLI status describes this named process/checkout context and successful model access is not established.", if self.cli == "opencode" { " This installer selects OpenCode v2." } else { "" })),
            None => ((!self.login_command.is_empty()).then(||self.login_command.clone()), String::from("Run the login command explicitly on this host if needed, then Re-check. CLI status describes this named process/checkout context; a signed-in CLI launches without a warning.")),
        };
        crate::doctor::Check {
            check: format!("{} authentication", self.cli),
            outcome,
            ok: outcome == crate::doctor::Outcome::Pass,
            detail: self.reason.clone(),
            remedy,
            guidance: Some(guidance),
            host: self.host.clone(),
            target: Some(self.target.clone()),
            context: self.context.clone(),
            method: self.method.clone(),
            observed_ms: self.observed_ms,
        }
    }
}

static CONTEXT_WORKERS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
pub struct Cache {
    state: Mutex<CacheState>,
    context_workers: Arc<tokio::sync::Semaphore>,
}
impl Default for Cache {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            context_workers: CONTEXT_WORKERS
                .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2)))
                .clone(),
        }
    }
}
#[derive(Default)]
struct CacheState {
    entries: HashMap<u64, CacheEntry>,
    generation: u64,
    /// Counts entries stored. An attempt records it when it begins, so an entry
    /// stored later has a larger number: "created after this attempt began".
    stored: u64,
    /// One lock per context key, held while a non-forced observation of that
    /// key is probing, so overlapping observers share one probe and one
    /// context id instead of each minting its own.
    flights: HashMap<u64, Arc<tokio::sync::Mutex<()>>>,
}
struct ObservationAttempt {
    /// The cache generation this attempt may write under. A leader that a
    /// Re-check superseded takes the new generation, to look again.
    generation: std::sync::atomic::AtomicU64,
    /// `CacheState::stored` when the attempt began; see `Cache::remember`.
    began: u64,
    resolved: Mutex<Option<(u64, Observation)>>,
}
impl ObservationAttempt {
    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn adopt_current(&self, cache: &Cache) {
        let current = cache.state.lock().unwrap().generation;
        self.generation
            .store(current, std::sync::atomic::Ordering::SeqCst);
    }
}
/// What `Cache::remember` did with a result.
enum Remembered {
    Stored,
    /// The key already holds a fresh entry that this result may not replace: one
    /// created after the attempt began (a concurrent Re-check or leader), or any
    /// fresh entry when the result is only "unable to determine". It carries that
    /// entry, which is the attempt's answer, so no two callers hold different
    /// context ids for the key.
    Existing(Box<Observation>),
    /// A Re-check superseded the work: nothing was cached; carries the fresh
    /// entry already cached for the key, if any.
    Superseded(Option<Box<Observation>>),
}
struct CacheEntry {
    value: Observation,
    created: tokio::time::Instant,
    /// The `CacheState::stored` count this entry was stored under.
    sequence: u64,
}
impl CacheEntry {
    fn fresh(&self, now: u64) -> bool {
        self.created.elapsed() < Duration::from_millis(FRESH_MS) && self.value.fresh(now)
    }
}
impl Cache {
    pub async fn observe(
        &self,
        selection: &Selection,
        host: &str,
        target: &HerdrTarget,
        path: Option<&str>,
        force: bool,
    ) -> Observation {
        self.observe_with_budget(selection, host, target, path, force, Duration::from_secs(5))
            .await
    }
    async fn observe_with_budget(
        &self,
        selection: &Selection,
        host: &str,
        target: &HerdrTarget,
        path: Option<&str>,
        force: bool,
        budget: Duration,
    ) -> Observation {
        let fallback=unavailable(selection,host,target,"Authentication refresh exceeded its five-second overall bound, including context resolution; no usable executable or authentication was established");
        let deadline = tokio::time::Instant::now() + budget;
        let (generation, began) = self.begin_observation(selection, host, target, force);
        let attempt = ObservationAttempt {
            generation: generation.into(),
            began,
            resolved: Mutex::new(None),
        };
        match tokio::time::timeout_at(
            deadline,
            self.observe_bounded(selection, host, target, path, force, &attempt),
        )
        .await
        {
            Ok(value) => value,
            Err(_) => {
                let snapshot = attempt.resolved.lock().unwrap().take();
                match snapshot {
                    Some((key, mut value)) => {
                        value.status = Status::UnableToDetermine;
                        value.observed_ms = crate::state::now_ms();
                        value.reason="Authentication compatibility/status work exceeded the overall refresh bound after executable/context resolution; authentication remains unable to determine".into();
                        // A superseded timed-out leader returns the newer cached
                        // entry when there is one, like a finished leader; and a
                        // timeout never replaces a fresh entry.
                        loop {
                            match self.remember(key, value.clone(), &attempt) {
                                Remembered::Superseded(Some(newer))
                                | Remembered::Existing(newer) => break *newer,
                                // Superseded with nothing cached for the key:
                                // cache this result under the new generation, so
                                // the id returned is the one the cache holds.
                                Remembered::Superseded(None) => attempt.adopt_current(self),
                                Remembered::Stored => break value,
                            }
                        }
                    }
                    None => fallback,
                }
            }
        }
    }
    async fn observe_bounded(
        &self,
        selection: &Selection,
        host: &str,
        target: &HerdrTarget,
        path: Option<&str>,
        force: bool,
        attempt: &ObservationAttempt,
    ) -> Observation {
        if !crate::workflow::is_supported_cli(&selection.cli) {
            let mut result = unavailable(selection, host, target, "Not supported on this host");
            result.status = Status::Unsupported;
            return result;
        }
        let path = path
            .map(str::to_owned)
            .unwrap_or_else(|| std::env::var("PATH").unwrap_or_default());
        // A stalled filesystem can outlive cancellation; only two metadata
        // workers can exist in this process, and they never execute a CLI. The outer
        // deadline also covers waiting for this permit and joining the worker.
        let permit = match self.context_workers.clone().acquire_owned().await {
            Ok(v) => v,
            Err(_) => {
                return unavailable(
                    selection,
                    host,
                    target,
                    "Authentication context worker is unavailable",
                )
            }
        };
        let owned_selection = selection.clone();
        let owned_host = host.to_owned();
        let owned_target = target.clone();
        let owned_path = path.clone();
        let context = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            resolve_context(&owned_selection, &owned_host, &owned_target, &owned_path)
        })
        .await;
        let (key, executable, alternative, profile_scope) = match context {
            Ok(v) => v,
            Err(_) => {
                return unavailable(
                    selection,
                    host,
                    target,
                    "Authentication context could not be resolved",
                )
            }
        };
        // Single flight per context key: a concurrent preview and its confirm
        // must see one observation (one context id), not whichever probe wrote
        // last. A waiter takes the finished observation from the cache. A
        // forced Re-check always probes, and invalidates the cache itself.
        let _flight = if force {
            None
        } else {
            Some(self.flight(key).lock_owned().await)
        };
        let now = crate::state::now_ms();
        if !force {
            if let Some(value) = self
                .state
                .lock()
                .unwrap()
                .entries
                .get(&key)
                .filter(|v| v.fresh(now))
                .map(|v| v.value.clone())
            {
                return value;
            }
        }
        loop {
            let mut result = Observation {
                status: Status::UnableToDetermine,
                cli: selection.cli.clone(),
                host: host.into(),
                target: target.clone(),
                context: bounded_context(
                    "CLI-owned status in selected checkout ",
                    &selection.cwd,
                    if alternative {
                        "; invoking process environment; verified executable outside captured PATH"
                    } else {
                        "; invoking process environment"
                    },
                ),
                context_id: crate::random_hex(16),
                executable: executable
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                observed_ms: now,
                method: method(&selection.cli).into(),
                reason: String::new(),
                login_command: login(&selection.cli, None),
                alternative,
                version: None,
            };
            *attempt.resolved.lock().unwrap() = Some((key, result.clone()));
            if !crate::workflow::is_supported_cli(&selection.cli) {
                result.status = Status::Unsupported;
                result.reason = "Not supported on this host".into();
            } else if let Some(executable) = &executable {
                match probe(executable, selection, &path, &mut result.version).await {
                    Ok((code, stdout, stderr)) => {
                        let (mut status, mut reason) =
                            classify(&selection.cli, code, &stdout, &stderr);
                        if selection.cli == "codex"
                            && ["OPENAI_API_KEY", "CODEX_API_KEY"]
                                .iter()
                                .any(|k| std::env::var_os(k).is_some())
                        {
                            status = Status::UnableToDetermine;
                            reason="Codex status does not establish the environment-key authentication path selected for this launch";
                        }
                        if !selection.arguments.is_empty()
                            || selection.model.is_some()
                            || !profile_scope
                        {
                            status = Status::UnableToDetermine;
                            reason="CLI-owned status does not establish authentication with the selected launch/resume/model/profile arguments or incomplete configuration metadata scope";
                        }
                        result.status = status;
                        result.reason = reason.into();
                    }
                    Err((status, reason)) => {
                        result.status = status;
                        result.reason = reason.into();
                    }
                }
            } else {
                result.status = Status::Missing;
                result.reason="No usable executable was found in the selected execution PATH or verified standard alternative. Launch is blocked.".into();
            }
            result.observed_ms = crate::state::now_ms();
            // A leader that a Re-check superseded cannot cache its own result; it
            // returns the newer cached entry when there is one, so the caller never
            // holds a context id that no later observation can match.
            match self.remember(key, result.clone(), attempt) {
                Remembered::Stored => return result,
                Remembered::Existing(existing) => return *existing,
                Remembered::Superseded(Some(newer)) => return *newer,
                // A Re-check in another checkout wiped this key's entry and cached
                // nothing for it: look again under the new generation, so the id
                // handed out is the one the cache now holds. A second Re-check
                // can supersede that look too, so this repeats; the caller's
                // overall deadline is the only bound, and it adds no budget.
                Remembered::Superseded(None) => {
                    attempt.adopt_current(self);
                    continue;
                }
            }
        }
    }
    fn flight(&self, key: u64) -> Arc<tokio::sync::Mutex<()>> {
        let mut state = self.state.lock().unwrap();
        // Locks nobody holds or waits on are dropped, so the map stays small.
        state.flights.retain(|_, lock| Arc::strong_count(lock) > 1);
        state.flights.entry(key).or_default().clone()
    }
    fn begin_observation(
        &self,
        selection: &Selection,
        host: &str,
        target: &HerdrTarget,
        force: bool,
    ) -> (u64, u64) {
        let mut state = self.state.lock().unwrap();
        if force {
            state.generation = state.generation.wrapping_add(1);
            // Re-check commonly runs in the Diagnostics checkout, while a
            // launch uses a different checkout. Invalidate that CLI's sibling
            // contexts, without reusing the Diagnostics result as their proof.
            state.entries.retain(|_, entry| {
                entry.value.host != host
                    || &entry.value.target != target
                    || entry.value.cli != selection.cli
            });
        }
        (state.generation, state.stored)
    }
    fn remember(&self, key: u64, value: Observation, attempt: &ObservationAttempt) -> Remembered {
        let generation = attempt.generation();
        let mut state = self.state.lock().unwrap();
        // Work started before Re-check cannot put a stale negative back after
        // invalidation. Dropping other-scope in-flight writes is conservative;
        // their existing entries remain valid and future probes stay bounded.
        if state.generation != generation {
            let now = crate::state::now_ms();
            return Remembered::Superseded(
                state
                    .entries
                    .get(&key)
                    .filter(|entry| entry.fresh(now))
                    .map(|entry| Box::new(entry.value.clone())),
            );
        }
        // Two attempts that overlap (a slow Re-check and a leader that began
        // while it ran) would each replace the other's entry, and each caller
        // would hold a context id the cache no longer has. The entry stored
        // first wins and is returned to both. An "unable to determine" result
        // (a timeout) never replaces any fresh entry.
        let now = crate::state::now_ms();
        if let Some(existing) = state.entries.get(&key).filter(|entry| entry.fresh(now)) {
            if existing.sequence > attempt.began || value.status == Status::UnableToDetermine {
                return Remembered::Existing(Box::new(existing.value.clone()));
            }
        }
        state.stored += 1;
        let sequence = state.stored;
        let entries = &mut state.entries;
        entries.retain(|_, v| v.fresh(value.observed_ms));
        if entries.len() >= MAX_ENTRIES {
            entries.clear();
        }
        entries.insert(
            key,
            CacheEntry {
                value,
                created: tokio::time::Instant::now(),
                sequence,
            },
        );
        Remembered::Stored
    }
}

/// Builds `prefix + cwd + suffix`, shortening only the path (on a char
/// boundary, marked) so the whole string fits the hub's bound.
fn bounded_context(prefix: &str, cwd: &str, suffix: &str) -> String {
    const MARK: &str = "...(truncated)";
    if prefix.len() + cwd.len() + suffix.len() <= MAX_CONTEXT_BYTES {
        return format!("{prefix}{cwd}{suffix}");
    }
    debug_assert!(prefix.len() + suffix.len() + MARK.len() <= MAX_CONTEXT_BYTES);
    let mut keep = MAX_CONTEXT_BYTES.saturating_sub(prefix.len() + suffix.len() + MARK.len());
    while !cwd.is_char_boundary(keep) {
        keep -= 1;
    }
    format!("{prefix}{}{MARK}{suffix}", &cwd[..keep])
}
fn unavailable(
    selection: &Selection,
    host: &str,
    target: &HerdrTarget,
    reason: &str,
) -> Observation {
    Observation {
        status: Status::UnableToDetermine,
        cli: selection.cli.clone(),
        host: host.into(),
        target: target.clone(),
        context: bounded_context(
            "Selected checkout ",
            &selection.cwd,
            "; process context not established",
        ),
        context_id: crate::random_hex(16),
        executable: None,
        observed_ms: crate::state::now_ms(),
        method: method(&selection.cli).into(),
        reason: reason.into(),
        login_command: login(&selection.cli, None),
        alternative: false,
        version: None,
    }
}
fn resolve_context(
    selection: &Selection,
    host: &str,
    target: &HerdrTarget,
    path: &str,
) -> (u64, Option<PathBuf>, bool, bool) {
    let (executable, alternative) = resolve(selection, path);
    // Values are hashed in process only. They are never persisted, returned,
    // logged, or used as the public context ID. All inherited variables are
    // covered because CLI profiles/providers may depend on arbitrary keys.
    let mut env = std::env::vars_os().collect::<Vec<_>>();
    env.sort();
    let mut key = std::collections::hash_map::DefaultHasher::new();
    env.hash(&mut key);
    path.hash(&mut key);
    host.hash(&mut key);
    serde_json::to_vec(selection).unwrap().hash(&mut key);
    serde_json::to_vec(target).unwrap().hash(&mut key);
    if let Some(exe) = &executable {
        exe.hash(&mut key);
        if let Ok(m) = std::fs::metadata(exe) {
            (
                m.dev(),
                m.ino(),
                m.len(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
                m.mode(),
            )
                .hash(&mut key);
        }
    }
    let profile_scope = profile_metadata(selection, &mut key);
    (key.finish(), executable, alternative, profile_scope)
}
fn profile_metadata(selection: &Selection, key: &mut impl Hasher) -> bool {
    let ancestors = Path::new(&selection.cwd)
        .ancestors()
        .take(65)
        .collect::<Vec<_>>();
    let mut complete = ancestors.len() <= 64;
    let mut paths = Vec::new();
    for directory in ancestors.into_iter().take(64) {
        for relative in [
            ".claude/settings.json",
            ".claude/settings.local.json",
            ".codex/config.toml",
            "opencode.json",
            "opencode.jsonc",
            ".opencode/opencode.json",
            ".opencode/opencode.jsonc",
        ] {
            paths.push(directory.join(relative));
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        paths.extend([
            home.join(".claude/settings.json"),
            home.join(".codex/config.toml"),
            home.join(".config/opencode/opencode.json"),
            home.join(".config/opencode/opencode.jsonc"),
        ]);
    }
    for (variable, files) in [
        ("CLAUDE_CONFIG_DIR", &["settings.json"][..]),
        ("CODEX_HOME", &["config.toml"][..]),
        (
            "OPENCODE_CONFIG_DIR",
            &["opencode.json", "opencode.jsonc"][..],
        ),
        (
            "XDG_CONFIG_HOME",
            &["opencode/opencode.json", "opencode/opencode.jsonc"][..],
        ),
    ] {
        if let Some(dir) = std::env::var_os(variable) {
            for file in files {
                paths.push(PathBuf::from(&dir).join(file));
            }
        }
    }
    if let Some(path) = std::env::var_os("OPENCODE_CONFIG") {
        paths.push(PathBuf::from(path));
    }
    // Metadata only, never credential files or configuration contents. Cloud,
    // MDM, embedded and server-selected policies cannot be enumerated here;
    // native admission remains explicitly unverified regardless of these stamps.
    for path in [
        "/Library/Application Support/ClaudeCode/managed-settings.json",
        "/etc/claude-code/managed-settings.json",
        "/Library/Application Support/opencode/opencode.json",
        "/Library/Application Support/opencode/opencode.jsonc",
        "/etc/opencode/opencode.json",
        "/etc/opencode/opencode.jsonc",
    ] {
        paths.push(PathBuf::from(path));
    }
    paths.sort();
    paths.dedup();
    for path in paths {
        path.hash(key);
        match std::fs::metadata(path) {
            Ok(m) => Some((
                m.dev(),
                m.ino(),
                m.len(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            ))
            .hash(key),
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    complete = false;
                }
                None::<(u64, u64, u64, i64, i64, i64, i64)>.hash(key)
            }
        }
    }
    complete.hash(key);
    complete
}

fn usable(path: &Path) -> Option<PathBuf> {
    let p = path.canonicalize().ok()?;
    let m = std::fs::metadata(&p).ok()?;
    (m.is_file() && m.mode() & 0o111 != 0).then_some(p)
}
fn resolve(selection: &Selection, path: &str) -> (Option<PathBuf>, bool) {
    if let Some(exe) = &selection.executable {
        let usable = usable(Path::new(exe)).filter(|path| {
            selection.executable_image.as_ref().is_none_or(|image| {
                std::fs::metadata(path).is_ok_and(|m| {
                    m.dev() == image.device
                        && m.ino() == image.inode
                        && m.len() == image.size
                        && [m.mtime(), m.mtime_nsec()] == image.modified
                        && [m.ctime(), m.ctime_nsec()] == image.changed
                })
            })
        });
        return (usable, false);
    }
    if !crate::workflow::is_supported_cli(&selection.cli) {
        return (None, false);
    }
    for dir in std::env::split_paths(path) {
        let dir = if dir.is_absolute() {
            dir
        } else {
            Path::new(&selection.cwd).join(dir)
        };
        if let Some(p) = usable(&dir.join(&selection.cli)) {
            return (Some(p), false);
        }
    }
    // Do not source profiles or search credential/configuration directories.
    let mut alternatives = vec![
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/opt/homebrew/bin"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        alternatives.push(PathBuf::from(home).join(".local/bin"));
    }
    for dir in alternatives {
        if let Some(p) = usable(&dir.join(&selection.cli)) {
            return (Some(p), true);
        }
    }
    (None, false)
}
fn method(cli: &str) -> &str {
    match cli {
        "claude" => "claude auth status (bounded JSON)",
        "codex" => "codex login status (bounded stderr)",
        "opencode" => "opencode auth list (provider evidence only)",
        _ => "Not supported on this host",
    }
}
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
pub fn login(cli: &str, ssh: Option<(&str, &str)>) -> String {
    let cmd = match cli {
        "claude" => "claude auth login",
        "codex" => "codex login",
        "opencode" => "opencode auth login",
        _ => return String::new(),
    };
    ssh.map(|(executable, host)| {
        let executable = if executable == "ssh" {
            executable.into()
        } else {
            quote(executable)
        };
        format!("{executable} {} {}", quote(host), quote(cmd))
    })
    .unwrap_or_else(|| cmd.into())
}
async fn read(stream: impl AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>, &'static str> {
    let mut value = Vec::new();
    stream
        .take(limit as u64 + 1)
        .read_to_end(&mut value)
        .await
        .map_err(|_| "CLI status output could not be read")?;
    if value.len() > limit {
        Err("CLI status output exceeded its bounded limit")
    } else {
        Ok(value)
    }
}
/// The unreaped Child anchors both PID and its private session/group. No
/// caller may wait/try_wait until the one group signal has been disarmed.
enum GroupTermination {
    Complete,
    LeaderExitPending,
}
struct ProcessGroup {
    child: tokio::process::Child,
    pid: u32,
    signal_bound: bool,
}
impl ProcessGroup {
    fn new(child: tokio::process::Child) -> Result<Self, &'static str> {
        let pid = child.id().ok_or("CLI process identity unavailable")?;
        Ok(Self {
            child,
            pid,
            signal_bound: true,
        })
    }
    fn waitable(&mut self) -> Result<bool, &'static str> {
        let mut information = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        // WNOWAIT is essential: an exited leader still reserves its PID/session
        // through our signal. We never infer ownership from a recycled raw PID.
        let observed = unsafe {
            libc::waitid(
                libc::P_PID,
                self.pid as libc::id_t,
                &mut information,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if observed != 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                return Ok(false);
            }
            self.signal_bound = false;
            return Err(
                "CLI child wait ownership could not be established; no group signal attempted",
            );
        }
        Ok(unsafe { information.si_pid() } == self.pid as libc::pid_t)
    }
    async fn observe_exit(&mut self) -> Result<(), &'static str> {
        loop {
            if self.waitable()? {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    fn terminate_before_reap(&mut self) -> Result<GroupTermination, &'static str> {
        if !self.signal_bound {
            return Ok(GroupTermination::Complete);
        }
        let exited = self.waitable()?;
        // Disarm BEFORE signalling or awaiting a reap. Drop can never signal
        // this numeric PGID again after Child::wait releases the leader PID.
        self.signal_bound = false;
        if unsafe { libc::kill(-(self.pid as libc::pid_t), libc::SIGKILL) } != 0 {
            let error = std::io::Error::last_os_error().raw_os_error();
            if error == Some(libc::ESRCH) {
                return Ok(GroupTermination::Complete);
            }
            // Darwin returns EPERM when only the exited, unreaped leader
            // remains. Its disappearance from getpgid is insufficient: live
            // children can still occupy that same private group.
            if error == Some(libc::EPERM)
                && crate::process_identity::private_group_contains_only_leader(self.pid)
                    .map_err(|_| "Owned CLI private-group membership could not be verified")?
            {
                return Ok(if exited || self.waitable()? {
                    GroupTermination::Complete
                } else {
                    GroupTermination::LeaderExitPending
                });
            }
            return Err("Owned CLI process group could not be terminated");
        }
        Ok(GroupTermination::Complete)
    }
}
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        let _ = self.terminate_before_reap();
    }
}
fn private_session(command: &mut tokio::process::Command) {
    // SAFETY: setsid is the only pre-exec operation and is async-signal-safe.
    // Successful spawn confirms the child owns its new session/group.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
}

fn advertised(cli: &str, output: &[u8], group: Option<&str>, wanted: &str) -> bool {
    let Ok(text) = std::str::from_utf8(output) else {
        return false;
    };
    // Colour is disabled for these fixed help/status subprocesses. Unexpected
    // control sequences are inconclusive rather than interpreted as commands.
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return false;
    }
    let mut commands = false;
    let mut compact = false;
    for line in text.lines() {
        let heading = line.trim();
        if heading == "Commands:" {
            commands = true;
            compact = false;
            continue;
        }
        if cli == "opencode"
            && heading
                .strip_suffix(':')
                .unwrap_or(heading)
                .eq_ignore_ascii_case("subcommands")
        {
            commands = true;
            compact = true;
            continue;
        }
        if commands && !line.starts_with(char::is_whitespace) && !line.trim().is_empty() {
            commands = false;
        }
        if !commands {
            continue;
        }
        let tokens = line.split_whitespace().collect::<Vec<_>>();
        let prefix = if cli == "opencode" && !compact {
            let mut p = vec!["opencode"];
            if let Some(group) = group {
                p.push(group);
            }
            p.push(wanted);
            p
        } else {
            vec![wanted]
        };
        if tokens.starts_with(&prefix) {
            return true;
        }
    }
    false
}
async fn probe(
    executable: &Path,
    selection: &Selection,
    path: &str,
    installed_version: &mut Option<String>,
) -> Result<(Option<i32>, Vec<u8>, Vec<u8>), (Status, &'static str)> {
    let (group, status) = match selection.cli.as_str() {
        "claude" => ("auth", "status"),
        "codex" => ("login", "status"),
        "opencode" => ("auth", "list"),
        _ => return Err((Status::Unsupported, "Unsupported status interface")),
    };
    let work = async {
        let version = command_output(executable, selection, path, &["--version"]).await?;
        *installed_version = std::str::from_utf8(&version.1)
            .ok()
            .filter(|_| version.0 == Some(0))
            .and_then(crate::doctor::version_number);
        if installed_version.is_none() {
            return Err((Status::UnableToDetermine,"Installed CLI version/interface could not be verified; no positional authentication command was attempted"));
        }
        let root = command_output(executable, selection, path, &["--help"]).await?;
        if root.0 != Some(0) || !advertised(&selection.cli, &root.1, None, group) {
            return Err((Status::UnableToDetermine,"Installed CLI does not unambiguously advertise the authentication command; no positional status or prompt was attempted"));
        }
        let nested = command_output(executable, selection, path, &[group, "--help"]).await?;
        if nested.0 != Some(0) || !advertised(&selection.cli, &nested.1, Some(group), status) {
            return Err((Status::UnableToDetermine,"Installed CLI does not unambiguously advertise the required status subcommand; no status or prompt was attempted"));
        }
        command_output(executable, selection, path, &[group, status]).await
    };
    tokio::time::timeout(Duration::from_secs(4),work).await.unwrap_or(Err((Status::UnableToDetermine,"CLI compatibility and authentication probe exceeded its four-second work bound within the five-second refresh budget; no status established")))
}
async fn command_output(
    executable: &Path,
    selection: &Selection,
    path: &str,
    args: &[&str],
) -> Result<(Option<i32>, Vec<u8>, Vec<u8>), (Status, &'static str)> {
    let mut command = tokio::process::Command::new(executable);
    command
        .args(args)
        .current_dir(&selection.cwd)
        .env("PATH", path)
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0")
        .env_remove("HERDR_SESSION")
        .env_remove("HERDR_SOCKET_PATH")
        .env_remove("HERDR_MACHINE")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(false);
    private_session(&mut command);
    let child = command
        .spawn()
        .map_err(|error|if matches!(error.kind(),std::io::ErrorKind::NotFound|std::io::ErrorKind::PermissionDenied){(Status::Missing,"The selected CLI executable is unavailable or cannot be executed; launch is blocked")}else{(Status::UnableToDetermine,"CLI status command could not start in this execution context")})?;
    let mut group =
        ProcessGroup::new(child).map_err(|reason| (Status::UnableToDetermine, reason))?;
    let stdout = group
        .child
        .stdout
        .take()
        .ok_or((Status::UnableToDetermine, "CLI status stdout unavailable"))?;
    let stderr = group
        .child
        .stderr
        .take()
        .ok_or((Status::UnableToDetermine, "CLI status stderr unavailable"))?;
    let output = async {
        let (stdout, stderr, ()) = tokio::try_join!(
            read(stdout, 32768),
            read(stderr, 4096),
            group.observe_exit()
        )?;
        Ok::<_, &'static str>((stdout, stderr))
    }
    .await;
    let terminated = match group.terminate_before_reap() {
        Ok(GroupTermination::LeaderExitPending) => {
            // Darwin can reject SIGKILL during the sole leader's exit before
            // waitid exposes its status. This is not success: retain the Child
            // and wait without reaping under the existing probe deadline, then
            // require the same exact private group before accepting its exit.
            group.observe_exit().await.and_then(|()| {
                crate::process_identity::private_group_contains_only_leader(group.pid)
                    .map_err(|_| "Owned CLI private-group membership could not be verified")
                    .and_then(|only| {
                        if only {
                            Ok(())
                        } else {
                            Err("Owned CLI private group retained other members")
                        }
                    })
            })
        }
        Ok(GroupTermination::Complete) => Ok(()),
        Err(reason) => Err(reason),
    };
    // No group signal remains armed while wait() may release/reuse this PID.
    let status = group
        .child
        .wait()
        .await
        .map_err(|_| (Status::UnableToDetermine, "CLI child could not be reaped"))?;
    terminated.map_err(|reason| (Status::UnableToDetermine, reason))?;
    let (stdout, stderr) = output.map_err(|reason| (Status::UnableToDetermine, reason))?;
    Ok((status.code(), stdout, stderr))
}
/// Deliberately returns fixed strings only. Unknown fields and raw replies,
/// including masked API keys and account identifiers, are discarded.
fn classify(cli: &str, code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> (Status, &'static str) {
    let unknown = (
        Status::UnableToDetermine,
        "CLI-owned status did not establish authentication for this launch context",
    );
    let (Ok(out), Ok(err)) = (std::str::from_utf8(stdout), std::str::from_utf8(stderr)) else {
        return unknown;
    };
    match cli {
        "claude"=>{
            let Ok(value)=serde_json::from_str::<serde_json::Value>(out)else{return unknown};
            match (code,value.get("loggedIn").and_then(|v|v.as_bool()),value.get("authMethod").and_then(|v|v.as_str())) {
                (Some(0),Some(true),Some("claude.ai"|"oauth_token"))=>(Status::SignedIn,"Claude reports signed in for this CLI-owned status context"),
                (Some(1),Some(false),Some("none"))=>(Status::SignedOut,"Claude reports signed out; login is required before launch"),
                _=>unknown,
            }
        }
        "codex"=>{
            let status=err.trim();
            if code==Some(1)&&status=="Not logged in" {(Status::SignedOut,"Codex reports signed out; login is required before launch")}
            else if code==Some(0)&&status=="Logged in using ChatGPT" {(Status::SignedIn,"Codex reports signed in using ChatGPT for this CLI-owned status context")}
            else {unknown}
        }
        "opencode"=>(Status::UnableToDetermine,"OpenCode provider/account listing alone does not verify authentication for the selected launch"),
        _=>(Status::Unsupported,"Not supported on this host"),
    }
}

#[cfg(test)]
pub(crate) fn owned_claude_status_script(body: &str) -> String {
    format!("#!/bin/sh\ncase \"$#:$1:$2\" in\n 1:--version:) printf '2.1.336\\n'; exit 0;;\n 1:--help:) printf 'Commands:\\n  auth  Manage authentication\\n'; exit 0;;\n 2:auth:--help) printf 'Commands:\\n  status  Authentication status\\n'; exit 0;;\n 2:auth:status) {body};;\n *) exit 93;;\nesac\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn context_stays_within_the_hub_bound_for_a_long_checkout_path() {
        let cwd = format!("/{}", "é".repeat(750));
        assert!(cwd.len() > 1400 && cwd.len() <= crate::MAX_PATH_BYTES);
        let target = HerdrTarget::tui("long");
        for (cli, host) in [("claude", "local"), ("claude", "linux"), ("other", "local")] {
            let selection = Selection {
                cli: cli.into(),
                cwd: cwd.clone(),
                model: None,
                executable: None,
                executable_image: None,
                arguments: vec![],
            };
            let observed = Cache::default()
                .observe(&selection, host, &target, Some("/nonexistent"), false)
                .await;
            assert!(
                observed.context.len() <= MAX_CONTEXT_BYTES,
                "{cli}/{host}: {}",
                observed.context.len()
            );
            assert!(observed.context.contains("truncated"));
        }
        let short = Selection {
            cli: "other".into(),
            cwd: "/short".into(),
            model: None,
            executable: None,
            executable_image: None,
            arguments: vec![],
        };
        let observed = Cache::default()
            .observe(&short, "local", &target, None, false)
            .await;
        assert!(observed.context.contains("/short") && !observed.context.contains("truncated"));
    }
    #[test]
    fn parser_never_promotes_provider_lists_errors_or_configured_keys() {
        assert_eq!(
            classify("opencode", Some(0), br#"{"providers":["anthropic"]}"#, b"").0,
            Status::UnableToDetermine
        );
        assert_eq!(
            classify(
                "codex",
                Some(0),
                b"",
                b"API key configured: sk-synthetic\nAuthentication checked on request"
            )
            .0,
            Status::UnableToDetermine
        );
        assert_eq!(
            classify("codex", Some(1), b"", b"Error loading auth").0,
            Status::UnableToDetermine
        );
        assert_eq!(
            classify("codex", Some(1), b"", b"Not logged in\n").0,
            Status::SignedOut
        );
        assert_eq!(
            classify(
                "claude",
                Some(0),
                br#"{"loggedIn":true,"authMethod":"api_key","email":"private@example.invalid"}"#,
                b""
            )
            .0,
            Status::UnableToDetermine
        );
        assert_eq!(
            classify(
                "claude",
                Some(0),
                br#"{"loggedIn":true,"authMethod":"claude.ai","unknown":"secret"}"#,
                b""
            )
            .0,
            Status::SignedIn
        );
        assert_eq!(
            classify(
                "claude",
                Some(1),
                br#"{"loggedIn":false,"authMethod":"none"}"#,
                b""
            )
            .0,
            Status::SignedOut
        );
        assert_eq!(
            classify("claude", Some(0), b"invalid", b"").0,
            Status::UnableToDetermine
        );
    }
    #[test]
    fn a_missing_cli_points_at_the_installer_and_every_other_status_keeps_the_login_command() {
        let mut o = Observation {
            status: Status::Missing,
            cli: "claude".into(),
            host: "local".into(),
            target: HerdrTarget::tui("test"),
            context: "test".into(),
            context_id: "opaque".into(),
            executable: None,
            observed_ms: 10,
            method: "test".into(),
            reason: "missing".into(),
            login_command: "claude auth login".into(),
            alternative: false,
            version: None,
        };
        for (cli, command) in [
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
            o.cli = cli.into();
            o.login_command = login(cli, None);
            let check = o.diagnostic_check();
            assert_eq!(check.remedy.as_deref(), Some(command));
            assert!(!check.guidance.as_deref().unwrap().contains("login command"));
            assert!(check.guidance.as_deref().unwrap().contains("not installed"));
            assert_eq!(
                check
                    .guidance
                    .as_deref()
                    .unwrap()
                    .contains("selects OpenCode v2"),
                cli == "opencode"
            );
            o.status = Status::SignedOut;
            let check = o.diagnostic_check();
            assert_eq!(check.remedy.as_deref(), Some(login(cli, None).as_str()));
            assert!(check.guidance.as_deref().unwrap().contains("login command"));
            o.status = Status::Missing;
        }
    }
    #[test]
    fn freshness_is_strict_and_clock_reversal_never_fresh() {
        let o = Observation {
            status: Status::SignedIn,
            cli: "claude".into(),
            host: "local".into(),
            target: HerdrTarget::tui("test"),
            context: "test".into(),
            context_id: "opaque".into(),
            executable: None,
            observed_ms: 10,
            method: "test".into(),
            reason: "test".into(),
            login_command: "claude auth login".into(),
            alternative: false,
            version: None,
        };
        assert!(o.fresh(10 + FRESH_MS - 1));
        assert!(!o.fresh(10 + FRESH_MS));
        assert!(!o.fresh(9));
        let mut signed_out = o.clone();
        signed_out.status = Status::SignedOut;
        assert!(
            signed_out.blocks(),
            "matching-context definitive signed-out blocks"
        );
        let native = signed_out.for_native_launch();
        assert_eq!(native.status, Status::SignedOut);
        assert!(
            native.blocks(),
            "a definitive selected preflight negative is never bypassable"
        );
        assert!(native.reason.contains("probe context"));
    }
    #[test]
    fn remote_login_quotes_entire_command() {
        assert_eq!(
            login("claude", Some(("ssh", "owner@host"))),
            "ssh 'owner@host' 'claude auth login'"
        );
    }
    #[test]
    fn remote_login_preserves_configured_wrapper_and_quotes_every_argument() {
        assert_eq!(
            login(
                "claude",
                Some(("/owned tool's/ssh wrapper", "owner's@host"))
            ),
            "'/owned tool'\\''s/ssh wrapper' 'owner'\\''s@host' 'claude auth login'"
        );
        assert_eq!(login("claude", None), "claude auth login");
        assert_eq!(login("codex", None), "codex login");
        assert_eq!(login("opencode", None), "opencode auth login");
    }
    #[test]
    fn only_an_opencode_too_old_for_the_adapter_on_the_selected_path_is_refused() {
        use crate::doctor::Outcome;
        let mut observed = unavailable(
            &Selection {
                cli: "opencode".into(),
                cwd: "/".into(),
                model: None,
                executable: None,
                executable_image: None,
                arguments: vec![],
            },
            "local",
            &HerdrTarget::tui("t"),
            "r",
        );
        let cases = [
            (Some("1.19.6"), false, Outcome::Fail, true),
            (Some("1.19.6"), true, Outcome::Warn, false),
            (Some("2.7.0"), false, Outcome::Pass, false),
            (Some("3.0.0"), false, Outcome::Warn, false),
            (None, false, Outcome::UnableToDetermine, false),
        ];
        for (version, alternative, outcome, refused) in cases {
            observed.version = version.map(str::to_owned);
            observed.alternative = alternative;
            assert_eq!(observed.compatibility_check().unwrap().outcome, outcome);
            assert_eq!(observed.launch_incompatibility().is_some(), refused);
        }
        observed.status = Status::Missing;
        assert!(observed.compatibility_check().is_none());
    }
    #[tokio::test]
    async fn owned_status_cache_is_context_bound_redacted_and_rechecked() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("claude");
        let count = dir.path().join("calls");
        std::fs::write(&exe,owned_claude_status_script(&format!("printf x >> {}; printf '%s\\n' '{{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"email\":\"PRIVATE_ACCOUNT_MARKER\",\"token\":\"PRIVATE_CREDENTIAL_MARKER\"}}'\n",quote(count.to_str().unwrap())))).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let selection = Selection {
            cli: "claude".into(),
            cwd: dir.path().to_string_lossy().into(),
            model: None,
            executable: Some(exe.to_string_lossy().into()),
            executable_image: None,
            arguments: vec![],
        };
        let target = HerdrTarget::tui("owned");
        let cache = Cache::default();
        let first = cache
            .observe(&selection, "local", &target, Some("/usr/bin:/bin"), false)
            .await;
        assert_eq!(first.status, Status::SignedIn);
        let second = cache
            .observe(&selection, "local", &target, Some("/usr/bin:/bin"), false)
            .await;
        assert_eq!(first.context_id, second.context_id);
        assert_eq!(std::fs::read_to_string(&count).unwrap(), "x");
        let serialized = serde_json::to_string(&first).unwrap();
        assert!(!serialized.contains("PRIVATE_"));
        std::fs::create_dir(dir.path().join(".claude")).unwrap();
        std::fs::write(dir.path().join(".claude/settings.json"), "{}").unwrap();
        let changed = cache
            .observe(&selection, "local", &target, Some("/usr/bin:/bin"), false)
            .await;
        assert_ne!(first.context_id, changed.context_id);
        let refreshed = cache
            .observe(&selection, "local", &target, Some("/usr/bin:/bin"), true)
            .await;
        assert_ne!(changed.context_id, refreshed.context_id);
        let mut model = selection.clone();
        model.model = Some("opus".into());
        assert_ne!(
            refreshed.context_id,
            cache
                .observe(&model, "local", &target, Some("/usr/bin:/bin"), false)
                .await
                .context_id
        );
        assert_ne!(
            refreshed.context_id,
            cache
                .observe(
                    &selection,
                    "local",
                    &HerdrTarget::tui("replacement"),
                    Some("/usr/bin:/bin"),
                    false
                )
                .await
                .context_id
        );
        assert_ne!(
            refreshed.context_id,
            cache
                .observe(&selection, "local", &target, Some("/bin"), false)
                .await
                .context_id
        );
    }
    #[tokio::test]
    async fn overlapping_observations_of_one_context_share_one_probe_and_one_context_id() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("claude");
        let count = dir.path().join("calls");
        // A status probe slow enough that the observations overlap.
        std::fs::write(&exe,owned_claude_status_script(&format!("printf x >> {}; sleep 0.4; printf '%s\\n' '{{\"loggedIn\":true,\"authMethod\":\"claude.ai\"}}'\n",quote(count.to_str().unwrap())))).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let selection = Selection {
            cli: "claude".into(),
            cwd: dir.path().to_string_lossy().into(),
            model: None,
            executable: Some(exe.to_string_lossy().into()),
            executable_image: None,
            arguments: vec![],
        };
        let target = HerdrTarget::tui("owned");
        let cache = Cache::default();
        let observe = |delay: u64| {
            let (cache, selection, target) = (&cache, &selection, &target);
            async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                cache
                    .observe(selection, "local", target, Some("/usr/bin:/bin"), false)
                    .await
            }
        };
        let (a, b, c) = tokio::join!(observe(0), observe(100), observe(200));
        assert_eq!(a.status, Status::SignedIn);
        assert_eq!(a.context_id, b.context_id);
        assert_eq!(a.context_id, c.context_id);
        assert_eq!(std::fs::read_to_string(&count).unwrap(), "x", "one probe");
        // A forced Re-check still probes and mints a new observation.
        let again = cache
            .observe(&selection, "local", &target, Some("/usr/bin:/bin"), true)
            .await;
        assert_ne!(again.context_id, a.context_id);
        assert_eq!(std::fs::read_to_string(&count).unwrap(), "xx");
    }
    #[tokio::test]
    async fn expired_cache_cannot_be_reused_after_clock_correction() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::default();
        let selection = Selection {
            cli: "claude".into(),
            cwd: dir.path().to_string_lossy().into(),
            model: None,
            executable: Some(dir.path().join("missing").to_string_lossy().into()),
            executable_image: None,
            arguments: vec![],
        };
        let target = HerdrTarget::tui("owned");
        let first = cache
            .observe(&selection, "local", &target, Some("/bin"), false)
            .await;
        assert_eq!(first.status, Status::Missing);
        for entry in cache.state.lock().unwrap().entries.values_mut() {
            entry.created = tokio::time::Instant::now() - Duration::from_millis(FRESH_MS);
        }
        let second = cache
            .observe(&selection, "local", &target, Some("/bin"), false)
            .await;
        assert_ne!(first.context_id, second.context_id);
    }
    #[tokio::test]
    async fn owned_timeout_and_oversized_output_remain_unknown() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("claude");
        let selection = Selection {
            cli: "claude".into(),
            cwd: dir.path().to_string_lossy().into(),
            model: None,
            executable: Some(exe.to_string_lossy().into()),
            executable_image: None,
            arguments: vec![],
        };
        std::fs::write(&exe, "#!/bin/sh\nexec /bin/sleep 10\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let started = tokio::time::Instant::now();
        let result = Cache::default()
            .observe(
                &selection,
                "local",
                &HerdrTarget::tui("owned"),
                Some("/bin"),
                false,
            )
            .await;
        assert_eq!(result.status, Status::UnableToDetermine);
        assert!(result.reason.contains("bound"));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(result.executable.is_some());
        std::fs::write(
            &exe,
            format!("#!/bin/sh\nprintf '%s' '{}'\n", "x".repeat(32769)),
        )
        .unwrap();
        let result = Cache::default()
            .observe(
                &selection,
                "local",
                &HerdrTarget::tui("owned"),
                Some("/bin"),
                false,
            )
            .await;
        assert_eq!(result.status, Status::UnableToDetermine);
        assert!(result.reason.contains("limit"));
    }
    #[tokio::test]
    async fn recheck_does_not_recache_an_in_flight_old_signed_out_result() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let a = root.join("diagnostics");
        let b = root.join("launch");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let mode = dir.path().join("mode");
        let started = dir.path().join("old-probe-started");
        let release = dir.path().join("release-old-probe");
        let exe = dir.path().join("claude");
        std::fs::write(&mode, "signed-out").unwrap();
        let body = format!(
            "kind=$(/bin/cat {})\nif [ \"$PWD\" = {} ] && [ \"$kind\" = signed-out ]; then : > {}; while [ ! -e {} ]; do /bin/sleep 0.01; done; fi\nif [ \"$kind\" = signed-out ]; then printf '%s\\n' '{{\"loggedIn\":false,\"authMethod\":\"none\"}}'; exit 1; fi\nprintf '%s\\n' '{{\"loggedIn\":true,\"authMethod\":\"claude.ai\"}}'; exit 0\n",
            quote(mode.to_str().unwrap()),
            quote(b.to_str().unwrap()),
            quote(started.to_str().unwrap()),
            quote(release.to_str().unwrap())
        );
        std::fs::write(&exe, owned_claude_status_script(&body)).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let b_selection = Selection {
            cli: "claude".into(),
            cwd: b.to_string_lossy().into(),
            model: None,
            executable: Some(exe.to_string_lossy().into()),
            executable_image: None,
            arguments: vec![],
        };
        let cache = Arc::new(Cache::default());
        let target = HerdrTarget::tui("owned-recheck-race");
        // The default five-second budget could run out on a loaded machine
        // while the leader waits for the Re-check and then looks again.
        let budget = Duration::from_secs(30);
        let old = tokio::spawn({
            let cache = cache.clone();
            let selection = b_selection.clone();
            let target = target.clone();
            async move {
                cache
                    .observe_with_budget(&selection, "local", &target, Some("/bin"), false, budget)
                    .await
            }
        });
        until_exists(&started).await;
        std::fs::write(&mode, "signed-in").unwrap();
        let a_selection = Selection {
            cwd: a.to_string_lossy().into(),
            ..b_selection.clone()
        };
        let checked = cache
            .observe_with_budget(&a_selection, "local", &target, Some("/bin"), true, budget)
            .await;
        // Release before assertions so even a failed check drains the old CLI.
        std::fs::write(&release, "release").unwrap();
        let old = old.await.unwrap();
        // The superseded leader looked again under the new generation, so it
        // never hands out the stale block, and its id is the cached one.
        assert_eq!(old.status, Status::SignedIn);
        assert_eq!(checked.status, Status::SignedIn);
        let current = cache
            .observe(&b_selection, "local", &target, Some("/bin"), false)
            .await;
        assert_eq!(
            current.status,
            Status::SignedIn,
            "an older in-flight probe must not restore the block after Re-check"
        );
        assert_eq!(current.context_id, old.context_id);
    }
    #[tokio::test]
    async fn explicit_recheck_refreshes_signed_out_sibling_checkout_without_image_changes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("diagnostics-checkout");
        let b = dir.path().join("launch-checkout");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let mode = dir.path().join("status-mode");
        let calls = dir.path().join("status-calls");
        let exe = dir.path().join("claude");
        std::fs::write(&mode, "signed-out").unwrap();
        let body = format!(
            "printf '%s\\n' \"$PWD\" >> {}\nif [ \"$(/bin/cat {})\" = signed-out ]; then printf '%s\\n' '{{\"loggedIn\":false,\"authMethod\":\"none\"}}'; exit 1; fi\nprintf '%s\\n' '{{\"loggedIn\":true,\"authMethod\":\"claude.ai\"}}'; exit 0\n",
            quote(calls.to_str().unwrap()),
            quote(mode.to_str().unwrap())
        );
        std::fs::write(&exe, owned_claude_status_script(&body)).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let image_before = std::fs::metadata(&exe).unwrap();
        let mut selection = Selection {
            cli: "claude".into(),
            cwd: b.to_string_lossy().into(),
            model: None,
            executable: Some(exe.to_string_lossy().into()),
            executable_image: None,
            arguments: vec![],
        };
        let cache = Cache::default();
        let target = HerdrTarget::tui("owned-recheck");
        let old = cache
            .observe(&selection, "local", &target, Some("/bin"), false)
            .await;
        assert_eq!(old.status, Status::SignedOut);
        // This owned mode file is read only by the synthetic CLI. It is not
        // executable/profile metadata, and does not change the cache identity.
        std::fs::write(&mode, "signed-in").unwrap();
        selection.cwd = a.to_string_lossy().into();
        let checked = cache
            .observe(&selection, "local", &target, Some("/bin"), true)
            .await;
        assert_eq!(checked.status, Status::SignedIn);
        selection.cwd = b.to_string_lossy().into();
        let current = cache
            .observe(&selection, "local", &target, Some("/bin"), false)
            .await;
        assert_eq!(
            current.status,
            Status::SignedIn,
            "Re-check at diagnostics A must release the cached signed-out block at launch B"
        );
        assert_ne!(current.context_id, old.context_id);
        let image_after = std::fs::metadata(&exe).unwrap();
        assert_eq!(
            (
                image_before.ino(),
                image_before.len(),
                image_before.mtime(),
                image_before.mtime_nsec()
            ),
            (
                image_after.ino(),
                image_after.len(),
                image_after.mtime(),
                image_after.mtime_nsec()
            )
        );
        assert_eq!(std::fs::read_to_string(calls).unwrap().lines().count(), 3);
    }
    #[tokio::test]
    async fn overall_refresh_deadline_covers_context_worker_wait_without_starting_a_probe() {
        let cache = Cache {
            state: Mutex::default(),
            context_workers: Arc::new(tokio::sync::Semaphore::new(2)),
        };
        let _workers = cache
            .context_workers
            .clone()
            .acquire_many_owned(2)
            .await
            .unwrap();
        let selection = Selection {
            cli: "claude".into(),
            cwd: "/owned-context-not-read".into(),
            model: None,
            executable: Some("/owned-probe-must-not-start".into()),
            executable_image: None,
            arguments: vec![],
        };
        let result = cache
            .observe_with_budget(
                &selection,
                "local",
                &HerdrTarget::tui("owned"),
                Some("/not-read"),
                false,
                Duration::from_millis(20),
            )
            .await;
        assert_eq!(result.status, Status::UnableToDetermine);
        assert!(result.executable.is_none());
        assert!(result.reason.contains("including context resolution"));
        assert!(cache.state.lock().unwrap().entries.is_empty());
    }
    /// A fake `claude` whose status probe blocks (after touching
    /// `<dir>/started-<cwd basename>`) until `<dir>/release` exists while
    /// `<dir>/mode` holds `block`, and otherwise answers signed in at once.
    fn gated_claude(dir: &Path) -> String {
        use std::os::unix::fs::PermissionsExt;
        let exe = dir.join("claude");
        let body = format!(
            "kind=$(/bin/cat {mode})\nif [ \"$kind\" = block ]; then : > {dir}/started-\"${{PWD##*/}}\"; while [ ! -e {release} ]; do /bin/sleep 0.01; done; fi\nprintf '%s\\n' '{{\"loggedIn\":true,\"authMethod\":\"claude.ai\"}}'; exit 0\n",
            mode = quote(dir.join("mode").to_str().unwrap()),
            dir = quote(dir.to_str().unwrap()),
            release = quote(dir.join("release").to_str().unwrap()),
        );
        std::fs::write(&exe, owned_claude_status_script(&body)).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(dir.join("mode"), "block").unwrap();
        exe.to_string_lossy().into_owned()
    }

    /// Writes `release` when dropped, so a test that fails part-way still lets
    /// the fake CLI's blocked probe finish.
    struct ReleaseOnDrop(PathBuf);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "x");
        }
    }

    fn gated_selection(exe: &str, cwd: &Path) -> Selection {
        Selection {
            cli: "claude".into(),
            cwd: cwd.to_string_lossy().into(),
            model: None,
            executable: Some(exe.into()),
            executable_image: None,
            arguments: vec![],
        }
    }

    async fn until_exists(path: &Path) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !path.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{} never appeared", path.display()));
    }

    fn no_flight_is_held(cache: &Cache) -> bool {
        cache
            .state
            .lock()
            .unwrap()
            .flights
            .values()
            .all(|lock| lock.try_lock().is_ok())
    }

    /// Tasks queued behind the holder of a flight: the cache's map and the
    /// holder's guard each keep one reference to the flight's lock, and every
    /// task waiting in `lock_owned` keeps one more.
    fn queued_on_flights(cache: &Cache) -> usize {
        cache
            .state
            .lock()
            .unwrap()
            .flights
            .values()
            .map(|lock| Arc::strong_count(lock).saturating_sub(2))
            .sum()
    }

    /// Real time: wait until `count` tasks are queued behind a flight holder.
    async fn until_queued(cache: &Cache, count: usize) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while queued_on_flights(cache) < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{count} task(s) never queued behind the flight"));
    }

    /// Call once everything that needs real time has happened (the probe is
    /// running and blocked, the marker files exist, any waiter is queued, any
    /// re-check has finished). The clock stops, so the runtime jumps to the
    /// leader's 3 s deadline as soon as it is idle instead of the test waiting
    /// it out. This does not remove the real-time window before this call: a
    /// leader can still time out before it under a very heavy load, exactly as
    /// before; it only stops the test spending the remaining seconds.
    /// A test that then runs a real probe must `resume()` first.
    fn freeze_clock_until_leader_deadline() {
        tokio::time::pause();
    }

    #[tokio::test]
    async fn a_timed_out_leader_leaves_no_stuck_flight_and_waiters_and_later_calls_return() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let work = root.join("work");
        std::fs::create_dir(&work).unwrap();
        let exe = gated_claude(&root);
        let selection = gated_selection(&exe, &work);
        let target = HerdrTarget::tui("owned-flight");
        let cache = Arc::new(Cache::default());
        let observe = |cache: Arc<Cache>, budget: Duration, force: bool| {
            let (selection, target) = (selection.clone(), target.clone());
            tokio::spawn(async move {
                cache
                    .observe_with_budget(&selection, "local", &target, Some("/bin"), force, budget)
                    .await
            })
        };
        // Whatever happens, never leave the probe's shell loop running.
        let _drain = ReleaseOnDrop(root.join("release"));
        // The leader's probe blocks; its budget is generous enough that the
        // probe has started well before it runs out, so the timeout always
        // fires with the probe blocked inside the CLI.
        let leader = observe(cache.clone(), Duration::from_secs(3), false);
        until_exists(&root.join("started-work")).await;
        // A waiter queues on the leader's flight with a generous budget.
        let waiter = observe(cache.clone(), Duration::from_secs(20), false);
        until_queued(&cache, 1).await;
        freeze_clock_until_leader_deadline();
        let leader = leader.await.unwrap();
        assert_eq!(leader.status, Status::UnableToDetermine);
        assert!(leader.reason.contains("overall refresh bound"));
        // The waiter returns once the leader's flight is gone, without a probe
        // of its own having to finish (the probe is still blocked): it reads
        // the leader's remembered result.
        let waiter = tokio::time::timeout(Duration::from_secs(10), waiter)
            .await
            .expect("waiter hung behind a timed-out leader")
            .unwrap();
        assert_eq!(waiter.context_id, leader.context_id);
        assert!(no_flight_is_held(&cache), "no stuck flight slot");
        // A later call does not hang either.
        let later = tokio::time::timeout(
            Duration::from_secs(10),
            cache.observe_with_budget(
                &selection,
                "local",
                &target,
                Some("/bin"),
                false,
                Duration::from_secs(20),
            ),
        )
        .await
        .expect("a later call hung");
        assert_eq!(later.context_id, leader.context_id);
        // The re-check below runs a real probe, so time runs in real time again.
        tokio::time::resume();
        // And once the CLI answers, a re-check returns the real status.
        std::fs::write(root.join("mode"), "answer").unwrap();
        let checked = tokio::time::timeout(
            Duration::from_secs(10),
            cache.observe_with_budget(
                &selection,
                "local",
                &target,
                Some("/bin"),
                true,
                Duration::from_secs(20),
            ),
        )
        .await
        .expect("a re-check hung");
        assert_eq!(checked.status, Status::SignedIn);
        std::fs::write(root.join("release"), "x").unwrap();
        assert!(no_flight_is_held(&cache));
    }

    #[tokio::test]
    async fn observations_of_different_keys_do_not_serialise() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let exe = gated_claude(&root);
        let target = HerdrTarget::tui("owned-two-keys");
        let cache = Arc::new(Cache::default());
        let spawn = |cwd: PathBuf| {
            let (cache, target, exe) = (cache.clone(), target.clone(), exe.clone());
            tokio::spawn(async move {
                cache
                    .observe(
                        &gated_selection(&exe, &cwd),
                        "local",
                        &target,
                        Some("/bin"),
                        false,
                    )
                    .await
            })
        };
        let first = spawn(a);
        let second = spawn(b);
        // Both probes are inside the CLI at once: neither waited for the other.
        until_exists(&root.join("started-a")).await;
        until_exists(&root.join("started-b")).await;
        std::fs::write(root.join("release"), "x").unwrap();
        let (first, second) = (first.await.unwrap(), second.await.unwrap());
        assert_eq!(first.status, Status::SignedIn);
        assert_eq!(second.status, Status::SignedIn);
        assert_ne!(first.context_id, second.context_id);
    }

    #[tokio::test]
    async fn a_changed_key_gets_a_different_context_id_and_the_same_key_reuses_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let exe = gated_claude(&root);
        std::fs::write(root.join("mode"), "answer").unwrap();
        let target = HerdrTarget::tui("owned-key");
        let cache = Cache::default();
        let observe = |selection: Selection, target: HerdrTarget| {
            let cache = &cache;
            async move {
                cache
                    .observe(&selection, "local", &target, Some("/bin"), false)
                    .await
            }
        };
        let first = observe(gated_selection(&exe, &a), target.clone()).await;
        assert_eq!(
            observe(gated_selection(&exe, &a), target.clone())
                .await
                .context_id,
            first.context_id,
            "the same key is one observation"
        );
        let other_dir = observe(gated_selection(&exe, &b), target.clone()).await;
        assert_ne!(other_dir.context_id, first.context_id, "checkout");
        let mut with_model = gated_selection(&exe, &a);
        with_model.model = Some("opus".into());
        let other_model = observe(with_model, target.clone()).await;
        assert_ne!(other_model.context_id, first.context_id, "model");
        let other_target = observe(gated_selection(&exe, &a), HerdrTarget::tui("elsewhere")).await;
        assert_ne!(other_target.context_id, first.context_id, "target");
    }

    #[tokio::test]
    async fn a_leader_superseded_by_a_recheck_returns_the_newer_cached_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let work = root.join("work");
        std::fs::create_dir(&work).unwrap();
        let exe = gated_claude(&root);
        let selection = gated_selection(&exe, &work);
        let target = HerdrTarget::tui("owned-superseded");
        let cache = Arc::new(Cache::default());
        let leader = tokio::spawn({
            let (cache, selection, target) = (cache.clone(), selection.clone(), target.clone());
            async move {
                cache
                    .observe(&selection, "local", &target, Some("/bin"), false)
                    .await
            }
        });
        until_exists(&root.join("started-work")).await;
        // The re-check overlaps the blocked leader and caches a newer entry.
        std::fs::write(root.join("mode"), "answer").unwrap();
        let checked = cache
            .observe(&selection, "local", &target, Some("/bin"), true)
            .await;
        assert_eq!(checked.status, Status::SignedIn);
        std::fs::write(root.join("release"), "x").unwrap();
        let leader = leader.await.unwrap();
        assert_eq!(
            leader.context_id, checked.context_id,
            "the superseded leader returns the cached newer entry, not its own uncached id"
        );
        let later = cache
            .observe(&selection, "local", &target, Some("/bin"), false)
            .await;
        assert_eq!(later.context_id, checked.context_id);
    }

    #[tokio::test]
    async fn a_timed_out_leader_superseded_by_a_recheck_returns_the_newer_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let work = root.join("work");
        std::fs::create_dir(&work).unwrap();
        let _drain = ReleaseOnDrop(root.join("release"));
        let exe = gated_claude(&root);
        let selection = gated_selection(&exe, &work);
        let target = HerdrTarget::tui("owned-timeout-superseded");
        let cache = Arc::new(Cache::default());
        let leader = tokio::spawn({
            let (cache, selection, target) = (cache.clone(), selection.clone(), target.clone());
            async move {
                cache
                    .observe_with_budget(
                        &selection,
                        "local",
                        &target,
                        Some("/bin"),
                        false,
                        Duration::from_secs(3),
                    )
                    .await
            }
        });
        until_exists(&root.join("started-work")).await;
        std::fs::write(root.join("mode"), "answer").unwrap();
        let checked = cache
            .observe(&selection, "local", &target, Some("/bin"), true)
            .await;
        assert_eq!(checked.status, Status::SignedIn);
        // The leader's budget now runs out with its probe still blocked.
        freeze_clock_until_leader_deadline();
        let leader = leader.await.unwrap();
        tokio::time::resume();
        assert_eq!(
            leader.context_id, checked.context_id,
            "the timed-out, superseded leader returns the cached newer entry"
        );
        assert_eq!(leader.status, Status::SignedIn);
    }

    #[tokio::test]
    async fn a_leader_superseded_by_a_recheck_in_another_checkout_reobserves_and_caches() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (work, diagnostics) = (root.join("work"), root.join("diagnostics"));
        std::fs::create_dir(&work).unwrap();
        std::fs::create_dir(&diagnostics).unwrap();
        let _drain = ReleaseOnDrop(root.join("release"));
        let exe = gated_claude(&root);
        let selection = gated_selection(&exe, &work);
        let target = HerdrTarget::tui("owned-superseded-elsewhere");
        let cache = Arc::new(Cache::default());
        let leader = tokio::spawn({
            let (cache, selection, target) = (cache.clone(), selection.clone(), target.clone());
            async move {
                cache
                    .observe(&selection, "local", &target, Some("/bin"), false)
                    .await
            }
        });
        until_exists(&root.join("started-work")).await;
        // A Re-check in a different checkout wipes this checkout's entry and
        // caches nothing for the leader's key.
        std::fs::write(root.join("mode"), "answer").unwrap();
        let checked = cache
            .observe(
                &gated_selection(&exe, &diagnostics),
                "local",
                &target,
                Some("/bin"),
                true,
            )
            .await;
        assert_eq!(checked.status, Status::SignedIn);
        std::fs::write(root.join("release"), "x").unwrap();
        let leader = leader.await.unwrap();
        // The leader looked again under the new generation: its answer is
        // cached, so the next observation (and a confirm) matches it.
        let later = cache
            .observe(&selection, "local", &target, Some("/bin"), false)
            .await;
        assert_eq!(
            later.context_id, leader.context_id,
            "the superseded leader's id must be the cached one"
        );
        assert_ne!(leader.context_id, checked.context_id);
    }

    /// A fake `claude` whose probes are numbered in the order they start: probe
    /// N touches `<dir>/started-N` and blocks until `<dir>/release-N` exists,
    /// then answers signed in. A test orders any number of overlapping probes
    /// exactly, with no sleeps.
    fn numbered_claude(dir: &Path) -> String {
        use std::os::unix::fs::PermissionsExt;
        let exe = dir.join("claude");
        let dir_q = quote(dir.to_str().unwrap());
        let body = format!(
            "n=1; while ! /bin/mkdir {dir_q}/probe-$n 2>/dev/null; do n=$((n+1)); done\n: > {dir_q}/started-$n\nwhile [ ! -e {dir_q}/release-$n ]; do /bin/sleep 0.01; done\nprintf '%s\\n' '{{\"loggedIn\":true,\"authMethod\":\"claude.ai\"}}'; exit 0\n",
        );
        std::fs::write(&exe, owned_claude_status_script(&body)).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        exe.to_string_lossy().into_owned()
    }

    /// Four checkouts of one CLI and an ordered probe script, for the tests in
    /// which Re-checks in other checkouts supersede a leader again and again.
    struct Numbered {
        root: PathBuf,
        selection: Selection,
        elsewhere: Selection,
        another: Selection,
        target: HerdrTarget,
        cache: Arc<Cache>,
        _drain: Vec<ReleaseOnDrop>,
        _dir: tempfile::TempDir,
    }
    impl Numbered {
        fn new(name: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            for checkout in ["work", "elsewhere", "another"] {
                std::fs::create_dir(root.join(checkout)).unwrap();
            }
            let exe = numbered_claude(&root);
            let in_checkout = |name: &str| gated_selection(&exe, &root.join(name));
            Self {
                selection: in_checkout("work"),
                elsewhere: in_checkout("elsewhere"),
                another: in_checkout("another"),
                target: HerdrTarget::tui(name),
                cache: Arc::new(Cache::default()),
                // Whatever happens, never leave a probe's shell loop running.
                _drain: (1..=12)
                    .map(|n| ReleaseOnDrop(root.join(format!("release-{n}"))))
                    .collect(),
                root,
                _dir: dir,
            }
        }
        fn observe(
            &self,
            selection: &Selection,
            force: bool,
            budget: Duration,
        ) -> tokio::task::JoinHandle<Observation> {
            let (cache, selection, target) =
                (self.cache.clone(), selection.clone(), self.target.clone());
            tokio::spawn(async move {
                cache
                    .observe_with_budget(&selection, "local", &target, Some("/bin"), force, budget)
                    .await
            })
        }
        async fn started(&self, probe: usize) {
            until_exists(&self.root.join(format!("started-{probe}"))).await;
        }
        fn release(&self, probe: usize) {
            std::fs::write(self.root.join(format!("release-{probe}")), "x").unwrap();
        }
        /// A Re-check in another checkout that finishes at once: it supersedes
        /// every leader that began earlier, and caches nothing for their keys.
        async fn recheck_elsewhere(&self, selection: &Selection, probe: usize) -> Observation {
            let recheck = self.observe(selection, true, Duration::from_secs(20));
            self.started(probe).await;
            self.release(probe);
            recheck.await.unwrap()
        }
        async fn cached_for_work(&self) -> Observation {
            self.cache
                .observe(&self.selection, "local", &self.target, Some("/bin"), false)
                .await
        }
    }

    #[tokio::test]
    async fn a_leader_superseded_again_while_it_reobserves_still_returns_the_cached_id() {
        let t = Numbered::new("owned-superseded-twice");
        let leader = t.observe(&t.selection, false, Duration::from_secs(20));
        t.started(1).await;
        // R1 wipes the leader's entry elsewhere; the leader's probe 1 finishes
        // and it looks again (probe 3), which R2, in a third checkout, also
        // supersedes. The last look (probe 5) is released in advance.
        let r1 = t.recheck_elsewhere(&t.elsewhere, 2).await;
        t.release(5);
        t.release(1);
        t.started(3).await;
        let r2 = t.recheck_elsewhere(&t.another, 4).await;
        t.release(3);
        let leader = leader.await.unwrap();
        assert_eq!(leader.status, Status::SignedIn, "{}", leader.reason);
        let later = t.cached_for_work().await;
        assert_eq!(
            later.context_id, leader.context_id,
            "the leader's id must be the one the cache holds"
        );
        assert_ne!(leader.context_id, r1.context_id);
        assert_ne!(leader.context_id, r2.context_id);
        assert!(
            !t.root.join("probe-6").exists(),
            "the later observation read the cache"
        );
    }

    #[tokio::test]
    async fn a_leader_that_a_second_recheck_supersedes_returns_that_rechecks_entry_for_its_key() {
        let t = Numbered::new("owned-superseded-then-stored");
        let leader = t.observe(&t.selection, false, Duration::from_secs(20));
        t.started(1).await;
        t.recheck_elsewhere(&t.elsewhere, 2).await;
        t.release(1);
        t.started(3).await;
        // R2 re-checks the leader's own checkout while it looks again, and
        // stores an entry for the leader's key.
        let r2 = t.recheck_elsewhere(&t.selection, 4).await;
        t.release(3);
        let leader = leader.await.unwrap();
        assert_eq!(leader.context_id, r2.context_id);
        assert_eq!(t.cached_for_work().await.context_id, r2.context_id);
    }

    #[tokio::test]
    async fn a_timed_out_leader_that_a_recheck_elsewhere_superseded_returns_the_cached_id() {
        let t = Numbered::new("owned-timeout-superseded-elsewhere");
        let leader = t.observe(&t.selection, false, Duration::from_secs(3));
        t.started(1).await;
        t.recheck_elsewhere(&t.elsewhere, 2).await;
        // The leader's budget runs out with probe 1 still blocked; nothing is
        // cached for its key, so the timed-out result is cached and returned.
        t.release(3);
        freeze_clock_until_leader_deadline();
        let leader = leader.await.unwrap();
        tokio::time::resume();
        assert_eq!(leader.status, Status::UnableToDetermine);
        assert!(leader.reason.contains("overall refresh bound"));
        let later = t.cached_for_work().await;
        assert_eq!(later.context_id, leader.context_id);
        assert!(!t.root.join("probe-3").exists());
    }

    /// A fake `claude` with two gated probes: the first invocation blocks
    /// until `<dir>/release-first` exists (after touching `started-first`), the
    /// second until `<dir>/release-second` (after touching `started-second`).
    /// Each then answers signed in. This orders two overlapping probes of one
    /// key exactly, with no sleeps in the test.
    fn staged_claude(dir: &Path) -> String {
        use std::os::unix::fs::PermissionsExt;
        let exe = dir.join("claude");
        let dir_q = quote(dir.to_str().unwrap());
        let body = format!(
            "if /bin/mkdir {dir_q}/first 2>/dev/null; then : > {dir_q}/started-first; gate={dir_q}/release-first; else : > {dir_q}/started-second; gate={dir_q}/release-second; fi\nwhile [ ! -e \"$gate\" ]; do /bin/sleep 0.01; done\nprintf '%s\\n' '{{\"loggedIn\":true,\"authMethod\":\"claude.ai\"}}'; exit 0\n",
        );
        std::fs::write(&exe, owned_claude_status_script(&body)).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        exe.to_string_lossy().into_owned()
    }

    /// A slow Re-check begins first and a leader begins while it runs, so both
    /// write under one generation. Whichever finishes second must return the
    /// entry the first stored, never replace it with its own context id.
    async fn overlapping_recheck_and_leader(recheck_finishes_first: bool) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let work = root.join("work");
        std::fs::create_dir(&work).unwrap();
        let _drain = (
            ReleaseOnDrop(root.join("release-first")),
            ReleaseOnDrop(root.join("release-second")),
        );
        let exe = staged_claude(&root);
        let selection = gated_selection(&exe, &work);
        let target = HerdrTarget::tui("owned-overlap");
        let cache = Arc::new(Cache::default());
        let spawn = |force: bool| {
            tokio::spawn({
                let (cache, selection, target) = (cache.clone(), selection.clone(), target.clone());
                async move {
                    cache
                        .observe(&selection, "local", &target, Some("/bin"), force)
                        .await
                }
            })
        };
        let recheck = spawn(true);
        until_exists(&root.join("started-first")).await;
        let leader = spawn(false);
        until_exists(&root.join("started-second")).await;
        let (first, second) = if recheck_finishes_first {
            ("release-first", "release-second")
        } else {
            ("release-second", "release-first")
        };
        std::fs::write(root.join(first), "x").unwrap();
        let (early, late) = if recheck_finishes_first {
            (recheck.await.unwrap(), {
                std::fs::write(root.join(second), "x").unwrap();
                leader.await.unwrap()
            })
        } else {
            (leader.await.unwrap(), {
                std::fs::write(root.join(second), "x").unwrap();
                recheck.await.unwrap()
            })
        };
        assert_eq!(
            late.context_id, early.context_id,
            "the later finisher returns the entry stored first"
        );
        let later = cache
            .observe(&selection, "local", &target, Some("/bin"), false)
            .await;
        assert_eq!(later.context_id, early.context_id, "and the cache holds it");
    }

    #[tokio::test]
    async fn a_slow_recheck_does_not_replace_a_leaders_entry_made_while_it_ran() {
        overlapping_recheck_and_leader(false).await;
    }

    #[tokio::test]
    async fn a_reprobing_leader_does_not_replace_a_rechecks_entry_made_while_it_ran() {
        overlapping_recheck_and_leader(true).await;
    }

    #[tokio::test]
    async fn a_timed_out_leader_never_caches_unable_over_a_fresh_entry_for_its_key() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let work = root.join("work");
        std::fs::create_dir(&work).unwrap();
        let _drain = (
            ReleaseOnDrop(root.join("release-first")),
            ReleaseOnDrop(root.join("release-second")),
        );
        let exe = staged_claude(&root);
        let selection = gated_selection(&exe, &work);
        let target = HerdrTarget::tui("owned-timeout-overlap");
        let cache = Arc::new(Cache::default());
        let recheck = tokio::spawn({
            let (cache, selection, target) = (cache.clone(), selection.clone(), target.clone());
            async move {
                cache
                    .observe(&selection, "local", &target, Some("/bin"), true)
                    .await
            }
        });
        until_exists(&root.join("started-first")).await;
        let leader = tokio::spawn({
            let (cache, selection, target) = (cache.clone(), selection.clone(), target.clone());
            async move {
                cache
                    .observe_with_budget(
                        &selection,
                        "local",
                        &target,
                        Some("/bin"),
                        false,
                        Duration::from_secs(3),
                    )
                    .await
            }
        });
        until_exists(&root.join("started-second")).await;
        // The Re-check finishes and caches while the leader's probe stays
        // blocked; the leader's budget then runs out.
        std::fs::write(root.join("release-first"), "x").unwrap();
        let checked = recheck.await.unwrap();
        assert_eq!(checked.status, Status::SignedIn);
        freeze_clock_until_leader_deadline();
        let leader = leader.await.unwrap();
        tokio::time::resume();
        assert_eq!(leader.status, Status::SignedIn, "{}", leader.reason);
        assert_eq!(leader.context_id, checked.context_id);
        let later = cache
            .observe(&selection, "local", &target, Some("/bin"), false)
            .await;
        assert_eq!(later.context_id, checked.context_id);
    }

    fn observation(status: Status) -> Observation {
        Observation {
            status,
            cli: "claude".into(),
            host: "local".into(),
            target: HerdrTarget::tui("remember"),
            context: String::new(),
            context_id: crate::random_hex(16),
            executable: None,
            observed_ms: crate::state::now_ms(),
            method: String::new(),
            reason: String::new(),
            login_command: String::new(),
            alternative: false,
            version: None,
        }
    }

    fn attempt_at(cache: &Cache) -> ObservationAttempt {
        let state = cache.state.lock().unwrap();
        ObservationAttempt {
            generation: state.generation.into(),
            began: state.stored,
            resolved: Mutex::new(None),
        }
    }

    #[test]
    fn remember_keeps_a_fresh_entry_against_unable_and_against_a_later_created_one() {
        let cache = Cache::default();
        let key = 7;
        let before = observation(Status::SignedIn);
        let early = attempt_at(&cache);
        // An entry from before an attempt began is replaced by its signed result.
        assert!(matches!(
            cache.remember(key, before.clone(), &early),
            Remembered::Stored
        ));
        let began_after = attempt_at(&cache);
        let replacement = observation(Status::SignedIn);
        assert!(matches!(
            cache.remember(key, replacement.clone(), &began_after),
            Remembered::Stored
        ));
        // ...but never an Unable result, even for an attempt that began after it.
        let began_later = attempt_at(&cache);
        match cache.remember(key, observation(Status::UnableToDetermine), &began_later) {
            Remembered::Existing(kept) => assert_eq!(kept.context_id, replacement.context_id),
            _ => panic!("an unable result must not replace a fresh entry"),
        }
        // An attempt that began before the entry was stored does not replace it
        // either, whatever it found.
        match cache.remember(key, observation(Status::SignedIn), &early) {
            Remembered::Existing(kept) => assert_eq!(kept.context_id, replacement.context_id),
            _ => panic!("an entry created after the attempt began must be kept"),
        }
        // With no fresh entry an Unable result is cached as before.
        assert!(matches!(
            cache.remember(8, observation(Status::UnableToDetermine), &early),
            Remembered::Stored
        ));
    }

    #[test]
    fn compatibility_requires_exact_advertised_commands_not_prose_or_prefixes() {
        assert!(advertised(
            "claude",
            b"Commands:\n  auth  Manage authentication\n",
            None,
            "auth"
        ));
        assert!(!advertised(
            "claude",
            b"Use auth to authenticate\n",
            None,
            "auth"
        ));
        assert!(!advertised(
            "claude",
            b"Commands:\n  authentication  Other command\n",
            None,
            "auth"
        ));
        assert!(!advertised(
            "claude",
            b"Commands:\n  login  Login only\n",
            Some("auth"),
            "status"
        ));
        assert!(advertised(
            "opencode",
            b"Commands:\n  opencode auth list  List credentials\n",
            Some("auth"),
            "list"
        ));
        assert!(!advertised(
            "opencode",
            b"Commands:\n  opencode auth login  Login\n",
            Some("auth"),
            "list"
        ));
    }
    #[test]
    fn opencode_compact_root_help_advertises_auth() {
        assert!(advertised(
            "opencode",
            b"SUBCOMMANDS\n  auth  Synthetic authentication command\nFLAGS\n  --help  Help\n",
            None,
            "auth"
        ));
    }
    #[test]
    fn opencode_compact_auth_help_advertises_list() {
        assert!(advertised(
            "opencode",
            b"Subcommands:\n  list  Synthetic provider list\nUSAGE\n  opencode auth [command]\n",
            Some("auth"),
            "list"
        ));
    }
    #[test]
    fn opencode_compact_help_rejects_other_sections_prefixes_and_controls() {
        for help in [
            "Use auth to authenticate\n",
            "SUBCOMMANDS\n  authentication  Other command\n",
            "SUBCOMMANDS\n  authx  Other command\n",
            "SUBCOMMANDS\nauth  Not an indented command row\n",
            "SUBCOMMANDS\n  run  Run\nFLAGS\n  auth  A prose example\n",
            "USAGE\n  auth  A prose example\n",
            "Commands:\n  auth  Not the existing qualified form\n",
            "\u{1b}[0mSUBCOMMANDS\n  auth  Control bytes are untrusted\n",
        ] {
            assert!(!advertised("opencode", help.as_bytes(), None, "auth"));
        }
        for help in [
            "Subcommands:\n  login  Login only\n",
            "Subcommands:\n  list-all  Another command\n",
            "SUBCOMMANDS\n  login  Login\nUSAGE\n  opencode auth list\n",
            "SUBCOMMANDS\n  list\u{7}  Unexpected control byte\n",
        ] {
            assert!(!advertised(
                "opencode",
                help.as_bytes(),
                Some("auth"),
                "list"
            ));
        }
        assert!(!advertised(
            "claude",
            b"SUBCOMMANDS\n  auth  Not a verified Claude interface\n",
            None,
            "auth"
        ));
    }
    #[tokio::test]
    async fn unsupported_root_or_subcommand_help_never_invokes_status_or_prompt() {
        use std::os::unix::fs::PermissionsExt;
        for (root, nested) in [
            (
                "Auth mentioned only in prose",
                "Commands:\n  status  Status",
            ),
            (
                "Commands:\n  auth  Authentication",
                "Status mentioned only in prose",
            ),
            ("Commands:\n  authx  Other", "Commands:\n  status  Status"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let exe = dir.path().join("claude");
            let marker = dir.path().join("must-not-run");
            let script=format!("#!/bin/sh\ncase \"$#:$1:$2\" in\n 1:--version:) printf '2.1.336\\n';;\n 1:--help:) printf '%s\\n' {};;\n 2:auth:--help) printf '%s\\n' {};;\n *) printf forbidden >> {}; exit 93;;\nesac\n",quote(root),quote(nested),quote(marker.to_str().unwrap()));
            std::fs::write(&exe, script).unwrap();
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
            let selection = Selection {
                cli: "claude".into(),
                cwd: dir.path().to_string_lossy().into(),
                model: None,
                executable: Some(exe.to_string_lossy().into()),
                executable_image: None,
                arguments: vec![],
            };
            let result = Cache::default()
                .observe(
                    &selection,
                    "local",
                    &HerdrTarget::tui("owned"),
                    Some("/bin"),
                    false,
                )
                .await;
            assert_eq!(result.status, Status::UnableToDetermine);
            assert!(
                !marker.exists(),
                "no unsupported positional status or prompt invocation"
            );
        }
    }
    #[tokio::test]
    async fn status_timeout_after_slow_context_retains_verified_snapshot_for_explicit_confirmation()
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("claude");
        let marker = dir.path().join("status-started");
        std::fs::write(
            &exe,
            owned_claude_status_script(&format!(
                "printf status >> {}; exec /bin/sleep 10\n",
                quote(marker.to_str().unwrap())
            )),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cache = Arc::new(Cache {
            state: Mutex::default(),
            context_workers: Arc::new(tokio::sync::Semaphore::new(2)),
        });
        let held = cache
            .context_workers
            .clone()
            .acquire_many_owned(2)
            .await
            .unwrap();
        let selection = Selection {
            cli: "claude".into(),
            cwd: dir.path().to_string_lossy().into(),
            model: None,
            executable: Some(exe.to_string_lossy().into()),
            executable_image: None,
            arguments: vec![],
        };
        let target = HerdrTarget::tui("owned");
        let pending = {
            let cache = cache.clone();
            let selection = selection.clone();
            let target = target.clone();
            tokio::spawn(async move {
                cache
                    .observe_with_budget(
                        &selection,
                        "local",
                        &target,
                        Some("/bin"),
                        false,
                        // The metadata and compatibility work must finish inside this
                        // budget for the status probe to start, and the probe's own
                        // four-second bound must not fire first.
                        Duration::from_secs(3),
                    )
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(40)).await;
        drop(held);
        let result = pending.await.unwrap();
        assert!(
            marker.exists(),
            "metadata and compatibility completed before timeout"
        );
        assert_eq!(result.status, Status::UnableToDetermine);
        assert!(result.executable.is_some());
        assert!(result
            .reason
            .contains("after executable/context resolution"));
        let cached = cache
            .observe(&selection, "local", &target, Some("/bin"), false)
            .await;
        assert_eq!(cached.context_id, result.context_id);
        assert_eq!(
            std::fs::read_to_string(marker).unwrap(),
            "status",
            "confirmation uses the same unknown snapshot without another status attempt"
        );
    }
    /// The PID a script recorded for its `/bin/sleep` child and that process's
    /// identity. The parent writes `$!` after fork, before the child necessarily
    /// finishes exec, so the identity is bound only once the expected image is
    /// mapped; a loaded machine can take a long time to get there.
    async fn owned_sleep_identity(
        marker: &Path,
    ) -> (u32, crate::process_identity::ProcessIdentity) {
        let expected = std::fs::canonicalize("/bin/sleep").unwrap();
        let mut last_observation = String::from("PID marker not ready");
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(pid) = std::fs::read_to_string(marker)
                    .unwrap_or_default()
                    .parse::<u32>()
                {
                    match crate::process_identity::ProcessIdentity::read(pid) {
                        Ok(identity) if std::path::Path::new(&identity.executable) == expected => {
                            break (pid, identity);
                        }
                        Ok(identity) => last_observation = identity.executable,
                        Err(error) => last_observation = error.to_string(),
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("owned sleep image not ready: {last_observation}"))
    }
    async fn assert_owned_descendant_absent(
        pid: u32,
        born: &crate::process_identity::ProcessIdentity,
    ) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match crate::process_identity::ProcessIdentity::read(pid) {
                    Ok(current) if current.started != born.started => break,
                    _ => {
                        let absent = unsafe { libc::kill(pid as libc::pid_t, 0) } == -1
                            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
                        if absent {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }
            }
        })
        .await
        .expect("the exact owned descendant birth must be gone; a reused PID is never signalled");
    }
    #[tokio::test]
    async fn group_signal_precedes_reap_and_cannot_rearm_after_leader_exit() {
        let mut command = tokio::process::Command::new("/bin/sh");
        command
            .args(["-c", "exit 7"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(false);
        private_session(&mut command);
        let mut group = ProcessGroup::new(command.spawn().unwrap()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), group.observe_exit())
            .await
            .unwrap()
            .unwrap();
        assert!(group.signal_bound);
        assert!(
            group.waitable().unwrap(),
            "WNOWAIT retains the exited leader before the group signal"
        );
        #[cfg(target_os = "macos")]
        assert!(crate::process_identity::private_group_contains_only_leader(group.pid).unwrap());
        group.terminate_before_reap().unwrap();
        assert!(!group.signal_bound);
        let status = group.child.wait().await.unwrap();
        assert_eq!(status.code(), Some(7));
        group.terminate_before_reap().unwrap();
        assert!(
            !group.signal_bound,
            "after reap termination is a no-op, never a raw PGID signal"
        );

        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("owned-child");
        let script = format!(
            "/bin/sleep 30 >/dev/null 2>&1 & printf '%s' \"$!\" > {}; exit 7",
            quote(marker.to_str().unwrap())
        );
        let mut command = tokio::process::Command::new("/bin/sh");
        command
            .args(["-c", &script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(false);
        private_session(&mut command);
        let mut group = ProcessGroup::new(command.spawn().unwrap()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), group.observe_exit())
            .await
            .unwrap()
            .unwrap();
        let (pid, born) = owned_sleep_identity(&marker).await;
        #[cfg(target_os = "macos")]
        assert!(
            !crate::process_identity::private_group_contains_only_leader(group.pid).unwrap(),
            "An exited leader cannot hide a live member of its private group"
        );
        group.terminate_before_reap().unwrap();
        assert!(!group.signal_bound);
        assert_eq!(group.child.wait().await.unwrap().code(), Some(7));
        assert_owned_descendant_absent(pid, &born).await;
    }
    #[tokio::test]
    async fn timeout_terminates_owned_descendants_before_the_unreaped_leader_is_released() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("claude");
        let marker = dir.path().join("owned-descendant");
        let body = format!(
            "/bin/sleep 30 &\nprintf '%s' \"$!\" > {}\nwait\n",
            quote(marker.to_str().unwrap())
        );
        std::fs::write(&executable, owned_claude_status_script(&body)).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let selection = Selection {
            cli: "claude".into(),
            cwd: dir.path().to_string_lossy().into(),
            model: None,
            executable: Some(executable.to_string_lossy().into()),
            executable_image: None,
            arguments: vec![],
        };
        let pending = tokio::spawn(async move {
            Cache::default()
                .observe_with_budget(
                    &selection,
                    "local",
                    &HerdrTarget::tui("owned"),
                    Some("/bin"),
                    false,
                    // Inside the probe's own four-second bound, and long enough
                    // that a loaded machine still starts the status script.
                    Duration::from_secs(3),
                )
                .await
        });
        let (pid, born) = owned_sleep_identity(&marker).await;
        let result = pending.await.unwrap();
        assert_eq!(result.status, Status::UnableToDetermine);
        assert_owned_descendant_absent(pid, &born).await;
    }
}
