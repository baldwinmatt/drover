//! Read-only GitHub observations. Credentials never enter domain state or the ledger.
use crate::artifacts::{repository, ArtifactIdentity, ArtifactReference, AttachmentScope};
use crate::state::{now_ms, StateData, Store};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepositoryWatch {
    #[serde(default = "watch_id")]
    pub id: String,
    pub project_id: String,
    pub repository: String,
    pub owner_login: String,
    pub last_sync_ms: Option<u64>,
    #[serde(default)]
    pub last_success_ms: Option<u64>,
    #[serde(default)]
    pub baselined_artifacts: BTreeSet<String>,
    #[serde(default)]
    pub check_baselines: BTreeMap<String, CheckBaseline>,
    pub error: Option<String>,
    /// Typed health of the last bounded check; `None` means healthy or not yet checked.
    #[serde(default)]
    pub health_code: Option<HealthCode>,
    #[serde(default)]
    pub health_since_ms: Option<u64>,
    /// Failing checks in a row, counted up to `PERSISTENT_FAILED_CHECKS` so a long
    /// outage does not rewrite the state on every poll.
    #[serde(default)]
    pub failed_checks_in_a_row: u8,
    /// When the unbroken run of failing checks began. Unlike `health_since_ms` it
    /// survives a change of failure code, so a watch that alternates between
    /// self-clearing codes still ages toward the owner's queue.
    #[serde(default)]
    pub failing_since_ms: Option<u64>,
    /// Whether a token is configured for the repository owner. Never the token.
    #[serde(default)]
    pub credential_configured: bool,
    /// Required checks could not be read for at least one observed pull request.
    #[serde(default)]
    pub checks_unavailable: bool,
    /// Whether review requests and awaiting threads here reach Needs you.
    #[serde(default = "counts_by_default")]
    pub counts_for_needs_you: bool,
    /// Review threads could not be read for at least one observed pull request.
    #[serde(default)]
    pub threads_unavailable: bool,
}
fn counts_by_default() -> bool {
    true
}
/// Fixed failure codes for a watch. Their messages are the only failure text
/// that reaches state, the ledger, logs and the UI.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HealthCode {
    NoCredential,
    CredentialRejected,
    InsufficientAccess,
    Inaccessible,
    RateLimited,
    Transport,
    Moved,
    ConfigError,
    Timeout,
    Unexpected,
}
impl HealthCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoCredential => "no_credential",
            Self::CredentialRejected => "credential_rejected",
            Self::InsufficientAccess => "insufficient_access",
            Self::Inaccessible => "inaccessible",
            Self::RateLimited => "rate_limited",
            Self::Transport => "transport",
            Self::Moved => "moved",
            Self::ConfigError => "config_error",
            Self::Timeout => "timeout",
            Self::Unexpected => "unexpected",
        }
    }
    pub fn message(self) -> &'static str {
        match self {
            Self::NoCredential => "No GitHub credential is configured for this repository owner",
            Self::CredentialRejected => "GitHub rejected the credential for this repository owner",
            Self::InsufficientAccess => "The credential does not have access to this repository",
            Self::Inaccessible => "Repository is inaccessible or unknown to GitHub",
            Self::RateLimited => "GitHub rate limited; polling suspended",
            Self::Transport => "Could not reach GitHub",
            Self::Moved => "GitHub repository moved; attach the new PR URL or update its watch",
            Self::ConfigError => "GitHub credential configuration is invalid",
            Self::Timeout => "GitHub did not respond in time",
            Self::Unexpected => "GitHub returned an unexpected response",
        }
    }
}
impl std::fmt::Display for HealthCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}
impl std::error::Error for HealthCode {}
/// Milliseconds since the epoch for GitHub's `YYYY-MM-DDTHH:MM:SSZ` form.
fn utc_ms(time: &str) -> Option<u64> {
    let (date, clock) = time.strip_suffix('Z')?.split_once('T')?;
    let numbers = |text: &str, separator| {
        let mut parts = text.split(separator).map(|p| p.parse::<u64>().ok());
        let all = (parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(all)
    };
    let (year, month, day) = numbers(date, '-')?;
    let (hour, minute, second) = numbers(clock, ':')?;
    if year < 1970 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since the epoch, counting years from March so leap days fall last.
    let year = year - u64::from(month <= 2);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = year * 365 + year / 4 - year / 100 + year / 400 + day_of_year - 719_468;
    Some((((days * 24 + hour) * 60 + minute) * 60 + second) * 1000)
}
/// Result of one bounded watch check, applied by watch identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchCheck {
    pub code: Option<HealthCode>,
    /// `None` leaves the stored boolean unchanged (for example on a config error).
    pub credential_configured: Option<bool>,
}
impl WatchCheck {
    pub fn healthy() -> Self {
        Self {
            code: None,
            credential_configured: None,
        }
    }
    pub fn failed(code: HealthCode) -> Self {
        Self {
            code: Some(code),
            credential_configured: None,
        }
    }
}
/// Map a GitHub failure to a fixed code. "No credential" comes only from the
/// local fact that no token is configured, and only where a token could matter.
pub fn classify(error: &anyhow::Error, credential_configured: bool) -> HealthCode {
    let code = error
        .downcast_ref::<HealthCode>()
        .copied()
        .unwrap_or(HealthCode::Unexpected);
    if !credential_configured
        && matches!(
            code,
            HealthCode::CredentialRejected
                | HealthCode::InsufficientAccess
                | HealthCode::Inaccessible
        )
    {
        HealthCode::NoCredential
    } else {
        code
    }
}
fn watch_id() -> String {
    format!("watch_{}", crate::random_hex(12))
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchIdentity {
    pub id: String,
    pub project_id: String,
    pub repository: String,
    pub owner_login: String,
}
/// A failure that can clear itself (rate limit, network, timeout) reaches the
/// attention queue only after this many failing checks in a row and 15 minutes;
/// [`RepositoryWatch::needs_owner`] and `watchNeedsOwner` in
/// `src/ui/script-state.js` apply the rule with both.
pub const PERSISTENT_FAILED_CHECKS: u8 = 3;

impl RepositoryWatch {
    /// Whether the watch's health is the owner's to act on at `now_ms`.
    pub fn needs_owner(&self, now_ms: u64) -> bool {
        match self.health_code {
            None => false,
            Some(HealthCode::RateLimited | HealthCode::Transport | HealthCode::Timeout) => {
                self.failed_checks_in_a_row >= PERSISTENT_FAILED_CHECKS
                    && self
                        .failing_since_ms
                        .or(self.health_since_ms)
                        .is_some_and(|since| now_ms.saturating_sub(since) >= 15 * 60 * 1000)
            }
            Some(_) => true,
        }
    }
    pub fn identity(&self) -> WatchIdentity {
        WatchIdentity {
            id: self.id.clone(),
            project_id: self.project_id.clone(),
            repository: self.repository.clone(),
            owner_login: self.owner_login.clone(),
        }
    }
    fn apply_check(&mut self, check: &WatchCheck) {
        // Only a transition moves the stamp, so steady refreshes stay unwritten.
        if self.health_since_ms.is_none() || self.health_code != check.code {
            self.health_since_ms = Some(now_ms());
        }
        self.health_code = check.code;
        self.failed_checks_in_a_row = if check.code.is_some() {
            (self.failed_checks_in_a_row + 1).min(PERSISTENT_FAILED_CHECKS)
        } else {
            0
        };
        self.failing_since_ms = match (check.code, self.failing_since_ms) {
            (Some(_), Some(since)) => Some(since),
            (Some(_), None) => Some(now_ms()),
            (None, _) => None,
        };
        if let Some(credential) = check.credential_configured {
            self.credential_configured = credential;
        }
        if check.code.is_some() {
            self.checks_unavailable = false;
        }
        self.error = check.code.map(|code| code.message().to_string());
    }
    fn matches(&self, id: &WatchIdentity) -> bool {
        self.id == id.id
            && self.project_id == id.project_id
            && self.repository == id.repository
            && self.owner_login == id.owner_login
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct RequiredCheckIdentity {
    pub context: String,
    pub app_id: Option<u64>,
}
impl RequiredCheckIdentity {
    fn key(&self) -> String {
        serde_json::to_string(self).expect("check identity is serializable")
    }
    fn matches_run(&self, run: &Value) -> bool {
        run["name"].as_str() == Some(self.context.as_str())
            && self
                .app_id
                .is_none_or(|id| run["app"]["id"].as_u64() == Some(id))
    }
    fn matches_status(&self, status: &Value) -> bool {
        // Commit statuses do not expose a verified GitHub App identity. They
        // can satisfy only policies that explicitly allow any producer.
        self.app_id.is_none() && status["context"].as_str() == Some(self.context.as_str())
    }
}
/// Only definitive results establish or advance a check's observable baseline.
/// Watch state owns one of these for each PR, independent of shared observations.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckBaseline {
    observed: BTreeSet<RequiredCheckIdentity>,
    failing: BTreeSet<RequiredCheckIdentity>,
}
impl CheckBaseline {
    fn advance(&mut self, current: &PullObservation) -> BTreeSet<RequiredCheckIdentity> {
        if !current.required_checks_known {
            return BTreeSet::new();
        }
        let required: BTreeSet<_> = current
            .observable_required_checks
            .union(&current.pending_required_checks)
            .cloned()
            .collect();
        self.observed.retain(|check| required.contains(check));
        self.failing.retain(|check| required.contains(check));
        let mut new_failures = BTreeSet::new();
        for check in &current.observable_required_checks {
            if current.failing_required_checks.contains(check) {
                if self.observed.contains(check) && !self.failing.contains(check) {
                    new_failures.insert(check.clone());
                }
                self.failing.insert(check.clone());
            } else {
                self.failing.remove(check);
            }
            self.observed.insert(check.clone());
        }
        new_failures
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullObservation {
    pub state: String,
    /// When GitHub says it was merged or closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_ms: Option<u64>,
    pub author: String,
    pub head_sha: String,
    /// The head branch. GitHub drops it with its repository; the last one seen is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<PullHead>,
    pub requested_reviewers: BTreeSet<String>,
    pub changes_requested_reviews: BTreeSet<String>,
    pub failing_required_checks: BTreeSet<RequiredCheckIdentity>,
    #[serde(default)]
    pub pending_required_checks: BTreeSet<RequiredCheckIdentity>,
    #[serde(default)]
    pub approved_reviews: BTreeSet<String>,
    pub required_checks_known: bool,
    #[serde(default)]
    pub check_access_error: bool,
    #[serde(default)]
    pub observable_required_checks: BTreeSet<RequiredCheckIdentity>,
    #[serde(default)]
    pub check_baseline: CheckBaseline,
    /// Unresolved review threads; `None` when they have never been read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_threads: Option<Vec<ReviewThread>>,
    /// The last attempt to read the threads failed.
    #[serde(default)]
    pub threads_unavailable: bool,
}
/// An unresolved review thread, reduced to who has spoken in it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewThread {
    pub latest_comment: String,
    pub latest_author: String,
    pub participants: BTreeSet<String>,
}
impl PullObservation {
    /// The latest comment of each thread waiting on `login`: one they wrote in, or
    /// any thread on their own pull request, where someone else spoke last.
    fn awaiting_reply(&self, login: &str) -> BTreeSet<&str> {
        self.open_threads
            .iter()
            .flatten()
            .filter(|t| {
                !t.latest_author.eq_ignore_ascii_case(login)
                    && (self.author.eq_ignore_ascii_case(login) || t.participants.contains(login))
            })
            .map(|t| t.latest_comment.as_str())
            .collect()
    }
    /// Whether this observation says anything about the required checks.
    pub(crate) fn checks_readable(&self) -> bool {
        self.required_checks_known && !self.check_access_error
    }
}
/// The branch a pull request merges from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullHead {
    /// Differs from the PR's repository for a PR from a fork.
    pub repository: String,
    pub branch: String,
}
#[derive(Clone)]
pub struct ProjectTarget {
    pub project_id: String,
    pub owner_login: String,
    pub discovered: bool,
    pub watch_id: Option<String>,
}
pub struct PullUpdate {
    pub repository: String,
    pub number: u64,
    pub title: String,
    pub observation: Result<PullObservation, String>,
    pub projects: Vec<ProjectTarget>,
}
/// Pull requests fetched at once; GitHub asks clients to keep concurrency low.
const CONCURRENT_PULLS: usize = 8;
/// How long one sync may take.
pub const SYNC_BUDGET: Duration = Duration::from_secs(20);
/// Responses kept for conditional requests. A pull request needs several, and a
/// request that misses counts against the rate limit.
const CACHED_BODIES: usize = 512;
const OFFICIAL_API: &str = "https://api.github.com";
const THREADS_QUERY: &str = "query($owner:String!,$name:String!,$number:Int!,$after:String){repository(owner:$owner,name:$name){pullRequest(number:$number){reviewThreads(first:50,after:$after){pageInfo{hasNextPage endCursor}nodes{isResolved comments(last:100){nodes{id state author{login}}}}}}}}";

pub struct SyncResult {
    /// The deadline left some watches or pull requests unread.
    pub cut_short: bool,
    pub pulls: Vec<PullUpdate>,
    pub watches: Vec<(WatchIdentity, WatchCheck)>,
}
fn provider_title(title: &str) -> String {
    let title: String = title
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect();
    if title.trim().is_empty() {
        "Pull request".into()
    } else {
        title.trim().into()
    }
}
#[derive(Default)]
pub(crate) struct Session {
    limited: BTreeMap<String, u64>,
    bodies: BTreeMap<(String, String), (String, Value)>,
    pulls_fetched: BTreeMap<(String, u64), tokio::time::Instant>,
}
#[derive(Clone)]
pub struct GitHub {
    client: reqwest::Client,
    base: String,
    tokens: BTreeMap<String, String>,
    session: Arc<Mutex<Session>>,
}
fn tokens_from_bytes(bytes: &[u8]) -> Result<BTreeMap<String, String>> {
    let supplied: BTreeMap<String, String> =
        serde_json::from_slice(bytes).context("invalid GitHub token file")?;
    let mut tokens = BTreeMap::new();
    for (owner, token) in supplied {
        let owner = owner.to_ascii_lowercase();
        anyhow::ensure!(
            !tokens.contains_key(&owner),
            "duplicate GitHub token owner: {owner}"
        );
        tokens.insert(owner, token);
    }
    Ok(tokens)
}
fn rate_limit_error(_until: u64) -> anyhow::Error {
    anyhow::Error::new(HealthCode::RateLimited)
}

/// The token file the hub reads from its config directory when none is named.
pub const TOKENS_FILE: &str = "github-tokens.json";

/// The token file the owner named in the environment, if any.
pub fn named_tokens_file() -> Option<PathBuf> {
    std::env::var_os("DROVER_GITHUB_TOKENS_FILE").map(PathBuf::from)
}

/// Owner login to token. A named file must exist; the default one need not.
fn read_tokens(named: Option<PathBuf>, config_dir: &Path) -> Result<BTreeMap<String, String>> {
    use std::os::unix::fs::PermissionsExt;
    let optional = named.is_none();
    let path = named.unwrap_or_else(|| config_dir.join(TOKENS_FILE));
    let meta = match std::fs::metadata(&path) {
        Err(error) if optional && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BTreeMap::new())
        }
        meta => meta.context("cannot read GitHub token file")?,
    };
    anyhow::ensure!(
        meta.permissions().mode() & 0o077 == 0,
        "GitHub token file must be private (0600)"
    );
    tokens_from_bytes(&std::fs::read(&path).context("cannot read GitHub token file")?)
}

impl GitHub {
    /// A client with the owner's tokens, read afresh: from the file
    /// `DROVER_GITHUB_TOKENS_FILE` names, else [`TOKENS_FILE`] in `config_dir`.
    pub fn configured(config_dir: &Path) -> Result<Self> {
        let base = std::env::var("DROVER_GITHUB_API_BASE").unwrap_or_else(|_| OFFICIAL_API.into());
        let url = url::Url::parse(&base)?;
        anyhow::ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && ((url.scheme() == "https" && url.host_str() == Some("api.github.com"))
                    || (url.scheme() == "http"
                        && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")))),
            "GitHub API must be api.github.com or an isolated loopback test server"
        );
        let tokens = read_tokens(named_tokens_file(), config_dir)?;
        anyhow::ensure!(
            tokens.is_empty() || url.host_str() == Some("api.github.com"),
            "credentials cannot be sent to a test API"
        );
        let mut client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none());
        if url.host_str() != Some("api.github.com") {
            client = client.no_proxy();
        }
        Ok(Self {
            client: client.build()?,
            base: base.trim_end_matches('/').into(),
            tokens,
            session: Default::default(),
        })
    }
    pub(crate) fn with_session(mut self, session: Arc<Mutex<Session>>) -> Self {
        self.session = session;
        self
    }
    pub fn credential_configured(&self, repository: &str) -> bool {
        self.tokens
            .contains_key(repository.split('/').next().unwrap_or(""))
    }
    /// One bounded, read-only request used when a watch is added.
    pub async fn check_watch(&self, watch: &RepositoryWatch) -> WatchCheck {
        let credential = self.credential_configured(&watch.repository);
        let result = self
            .get(
                &watch.repository,
                &format!("/repos/{}/pulls?state=open&per_page=1", watch.repository),
            )
            .await;
        WatchCheck {
            code: result.err().map(|e| classify(&e, credential)),
            credential_configured: Some(credential),
        }
    }
    fn credential_scope(&self, repository: &str) -> String {
        let token = self
            .tokens
            .get(repository.split('/').next().unwrap_or(""))
            .map(String::as_bytes)
            .unwrap_or_default();
        format!("{}:{}", self.base, crate::sha256_hex(token))
    }
    /// The response, with the cached body it was asked to validate.
    async fn response(
        &self,
        repository: &str,
        path: &str,
    ) -> Result<(reqwest::Response, Option<Value>)> {
        let scope = self.credential_scope(repository);
        let now = now_ms() / 1000;
        {
            let mut session = self.session.lock().unwrap();
            session.limited.retain(|_, until| *until > now);
            if let Some(until) = session.limited.get(&scope) {
                return Err(rate_limit_error(*until));
            }
        }
        let mut request = self
            .client
            .get(format!("{}{}", self.base, path))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("User-Agent", "drover");
        // Held until the reply, so a concurrent eviction cannot strand a 304.
        let cached = self
            .session
            .lock()
            .unwrap()
            .bodies
            .get(&(scope.clone(), path.to_owned()))
            .cloned();
        if let Some((etag, _)) = &cached {
            request = request.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        if let Some(token) = self.tokens.get(repository.split('/').next().unwrap_or("")) {
            request = request.bearer_auth(token);
        }
        let mut response = request.send().await.map_err(|e| {
            anyhow::Error::new(if e.is_timeout() {
                HealthCode::Timeout
            } else {
                HealthCode::Transport
            })
        })?;
        // A secondary rate limit is a 403 whose only marker is its message.
        let mut secondary = false;
        if response.status() == reqwest::StatusCode::FORBIDDEN
            && response.headers().get("retry-after").is_none()
            && response
                .headers()
                .get("x-ratelimit-remaining")
                .is_none_or(|v| v != "0")
        {
            let (status, headers) = (response.status(), response.headers().clone());
            let body = response.bytes().await.map_err(|e| {
                anyhow::Error::new(if e.is_timeout() {
                    HealthCode::Timeout
                } else {
                    HealthCode::Transport
                })
            })?;
            secondary = String::from_utf8_lossy(&body[..body.len().min(64 * 1024)])
                .to_ascii_lowercase()
                .contains("rate limit");
            let mut rebuilt = axum::http::Response::new(body);
            *rebuilt.status_mut() = status;
            *rebuilt.headers_mut() = headers;
            response = reqwest::Response::from(rebuilt);
        }
        let retry = response
            .headers()
            .get("retry-after")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| {
                s.parse::<u64>().ok().or_else(|| {
                    httpdate::parse_http_date(s)
                        .ok()
                        .and_then(|date| date.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|duration| duration.as_secs().saturating_sub(now))
                })
            });
        let exhausted = response
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|v| v == "0");
        let limited = response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
            || exhausted
            || secondary
            || (retry.is_some() && response.status() == reqwest::StatusCode::FORBIDDEN);
        if limited {
            let reset = response
                .headers()
                .get("x-ratelimit-reset")
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let until = reset
                .max(now.saturating_add(retry.unwrap_or_else(|| {
                    if reset > now {
                        reset - now
                    } else {
                        60
                    }
                })))
                .max(now + 1);
            let mut session = self.session.lock().unwrap();
            let limited_until = session.limited.entry(scope).or_default();
            *limited_until = until.max(*limited_until);
            // A conditional 304 still has its cached body to serve.
            if !response.status().is_success()
                && response.status() != reqwest::StatusCode::NOT_MODIFIED
            {
                return Err(rate_limit_error(until));
            }
        }
        if response.status().is_redirection()
            && response.status() != reqwest::StatusCode::NOT_MODIFIED
        {
            return Err(anyhow::Error::new(HealthCode::Moved));
        }
        Ok((response, cached.map(|(_, value)| value)))
    }
    async fn json(&self, repository: &str, path: &str) -> Result<Option<Value>> {
        let key = (self.credential_scope(repository), path.to_owned());
        let (response, cached) = self.response(repository, path).await?;
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            return cached
                .map(Some)
                .context("GitHub returned not-modified without a cached observation");
        }
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            self.session.lock().unwrap().bodies.remove(&key);
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(anyhow::Error::new(match response.status().as_u16() {
                401 => HealthCode::CredentialRejected,
                403 => HealthCode::InsufficientAccess,
                500..=599 => HealthCode::Transport,
                _ => HealthCode::Unexpected,
            }));
        }
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let value: Value = response.json().await.map_err(|e| {
            anyhow::Error::new(if e.is_timeout() {
                HealthCode::Timeout
            } else if e.is_decode() {
                HealthCode::Unexpected
            } else {
                HealthCode::Transport
            })
        })?;
        let mut session = self.session.lock().unwrap();
        session.bodies.remove(&key);
        if let Some(etag) = etag.filter(|_| value.to_string().len() <= 256 * 1024) {
            if session.bodies.len() >= CACHED_BODIES {
                if let Some(first) = session.bodies.keys().next().cloned() {
                    session.bodies.remove(&first);
                }
            }
            session.bodies.insert(key, (etag, value.clone()));
        }
        Ok(Some(value))
    }
    async fn get(&self, repository: &str, path: &str) -> Result<Value> {
        self.json(repository, path)
            .await?
            .ok_or_else(|| anyhow::Error::new(HealthCode::Inaccessible))
    }
    async fn policy(&self, repository: &str, path: &str) -> Result<Option<Value>> {
        self.json(repository, path).await
    }
    async fn policy_pages(&self, repository: &str, path: &str) -> Result<Option<Value>> {
        let mut all = Vec::new();
        for page in 1..=100 {
            let Some(value) = self
                .policy(repository, &format!("{path}?per_page=100&page={page}"))
                .await?
            else {
                anyhow::ensure!(page == 1, "a later GitHub policy page was unavailable");
                return Ok(None);
            };
            let items = value
                .as_array()
                .context("GitHub policy page was incomplete")?;
            all.extend(items.iter().cloned());
            if items.len() < 100 {
                return Ok(Some(Value::Array(all)));
            }
        }
        bail!("GitHub policy exceeds the observation page limit")
    }
    async fn paged(&self, repository: &str, path: &str, field: Option<&str>) -> Result<Vec<Value>> {
        let mut all = vec![];
        for page in 1..=100 {
            let sep = if path.contains('?') { '&' } else { '?' };
            let value = self
                .get(repository, &format!("{path}{sep}per_page=100&page={page}"))
                .await?;
            let items = field
                .map_or(&value, |field| &value[field])
                .as_array()
                .context("GitHub paged response was incomplete")?;
            all.extend(items.iter().cloned());
            if items.len() < 100 {
                return Ok(all);
            }
        }
        bail!("GitHub result exceeds the observation page limit")
    }
    async fn pages(&self, repository: &str, path: &str) -> Result<Vec<Value>> {
        self.paged(repository, path, None).await
    }
    async fn member_pages(&self, repository: &str, path: &str, field: &str) -> Result<Vec<Value>> {
        self.paged(repository, path, Some(field)).await
    }
    /// Whether review threads can be asked for: GraphQL refuses anonymous requests.
    fn reads_threads(&self, repository: &str) -> bool {
        self.credential_configured(repository) || self.base != OFFICIAL_API
    }
    /// Unresolved review threads, which only the GraphQL API reports. Its rate
    /// limit is separate from REST's, so it is suspended separately.
    async fn open_threads(&self, repository: &str, number: u64) -> Result<Vec<ReviewThread>> {
        let scope = format!("graphql:{}", self.credential_scope(repository));
        let (owner, name) = repository.split_once('/').context("invalid repository")?;
        let mut threads = vec![];
        let mut after = Value::Null;
        for _ in 0..20 {
            let now = now_ms() / 1000;
            if self
                .session
                .lock()
                .unwrap()
                .limited
                .get(&scope)
                .is_some_and(|until| *until > now)
            {
                return Err(rate_limit_error(0));
            }
            let mut request = self
                .client
                .post(format!("{}/graphql", self.base))
                .header("User-Agent", "drover")
                .json(&serde_json::json!({
                    "query": THREADS_QUERY,
                    "variables": {"owner": owner, "name": name, "number": number, "after": after},
                }));
            if let Some(token) = self.tokens.get(owner) {
                request = request.bearer_auth(token);
            }
            let response = request.send().await.context(HealthCode::Transport)?;
            let status = response.status();
            let header = |name: &str| {
                response
                    .headers()
                    .get(name)
                    .and_then(|h| h.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
            };
            let retry = header("retry-after");
            let reset =
                header("x-ratelimit-reset").filter(|_| header("x-ratelimit-remaining") == Some(0));
            let text = response.text().await.context(HealthCode::Transport)?;
            // A 403 may also be a permissions refusal, which must not suspend
            // the owner's other repositories.
            let limited = status == reqwest::StatusCode::TOO_MANY_REQUESTS
                || reset.is_some()
                || (status == reqwest::StatusCode::FORBIDDEN
                    && (retry.is_some() || text.to_ascii_lowercase().contains("rate limit")));
            if limited {
                let until = reset.unwrap_or(0).max(now + retry.unwrap_or(60));
                self.session
                    .lock()
                    .unwrap()
                    .limited
                    .insert(scope.clone(), until);
            }
            anyhow::ensure!(status.is_success(), HealthCode::Unexpected);
            let body: Value = serde_json::from_str(&text).context(HealthCode::Unexpected)?;
            let page = &body["data"]["repository"]["pullRequest"]["reviewThreads"];
            let nodes = page["nodes"].as_array().context(HealthCode::Unexpected)?;
            threads.extend(
                nodes
                    .iter()
                    .filter(|t| t["isResolved"] == false)
                    .filter_map(review_thread),
            );
            if page["pageInfo"]["hasNextPage"] != true {
                return Ok(threads);
            }
            after = page["pageInfo"]["endCursor"].clone();
        }
        bail!("GitHub result exceeds the observation page limit")
    }
    /// Pull requests `login` recently commented on in review, where a reply may
    /// be waiting although nobody requests their review any more.
    async fn commented_pulls(&self, repository: &str, login: &str) -> BTreeSet<u64> {
        let path =
            format!("/repos/{repository}/pulls/comments?sort=updated&direction=desc&per_page=100");
        let Ok(comments) = self.get(repository, &path).await else {
            return BTreeSet::new();
        };
        comments
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| {
                c["user"]["login"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(login))
            })
            .filter_map(|c| {
                c["pull_request_url"]
                    .as_str()?
                    .rsplit('/')
                    .next()?
                    .parse()
                    .ok()
            })
            .collect()
    }
    async fn pull(
        &self,
        repository: &str,
        number: u64,
        wants_threads: bool,
    ) -> Result<(String, PullObservation)> {
        let path = format!("/repos/{repository}/pulls/{number}");
        let pr = self.get(repository, &path).await?;
        let author = pr["user"]["login"]
            .as_str()
            .context("PR author missing")?
            .to_ascii_lowercase();
        let sha = pr["head"]["sha"]
            .as_str()
            .context("PR head missing")?
            .to_string();
        anyhow::ensure!(
            !sha.is_empty() && sha.chars().all(|c| c.is_ascii_alphanumeric()),
            "invalid PR head"
        );
        let head = pr["head"]["ref"]
            .as_str()
            .zip(pr["head"]["repo"]["full_name"].as_str())
            .map(|(branch, head_repository)| PullHead {
                repository: head_repository.to_ascii_lowercase(),
                branch: branch.to_string(),
            });
        let reviews = self.pages(repository, &format!("{path}/reviews")).await?;
        let requested = pr["requested_reviewers"]
            .as_array()
            .context("PR reviewers missing")?
            .iter()
            .filter_map(|u| u["login"].as_str().map(str::to_ascii_lowercase))
            .collect();
        let changes = reviews
            .iter()
            .filter(|r| r["state"] == "CHANGES_REQUESTED" && r["submitted_at"].is_string())
            .filter_map(|r| r["id"].as_u64().map(|id| id.to_string()))
            .collect();
        let branch = pr["base"]["ref"].as_str().context("PR base missing")?;
        let encoded: String = url::form_urlencoded::byte_serialize(branch.as_bytes()).collect();
        let protection = self
            .policy(
                repository,
                &format!(
                    "/repos/{repository}/branches/{encoded}/protection/required_status_checks"
                ),
            )
            .await;
        let rules = self
            .policy_pages(
                repository,
                &format!("/repos/{repository}/rules/branches/{encoded}"),
            )
            .await;
        // A ruleset may protect a branch with classic protection explicitly
        // disabled. That proves only classic absence, never ruleset absence.
        let needs_absence_check = matches!(protection, Ok(None)) || matches!(rules, Ok(None));
        let branch = if needs_absence_check {
            self.get(
                repository,
                &format!("/repos/{repository}/branches/{encoded}"),
            )
            .await
            .ok()
        } else {
            None
        };
        let unprotected = branch.as_ref().is_some_and(|b| b["protected"] == false);
        let classic_absent = unprotected
            || branch
                .as_ref()
                .is_some_and(|b| b["protection"]["enabled"] == false);
        let policy = required_checks(protection, rules, classic_absent, unprotected);
        let (known, required) = match policy {
            Ok(required) => (true, required),
            Err(_) => (false, BTreeSet::new()),
        };
        let mut failures = BTreeSet::new();
        let mut pending = BTreeSet::new();
        let mut check_access_error = false;
        if known && !required.is_empty() {
            let checks = self
                .member_pages(
                    repository,
                    &format!("/repos/{repository}/commits/{sha}/check-runs?filter=all"),
                    "check_runs",
                )
                .await;
            let statuses = self
                .member_pages(
                    repository,
                    &format!("/repos/{repository}/commits/{sha}/status"),
                    "statuses",
                )
                .await;
            check_access_error = checks.is_err()
                || (statuses.is_err() && required.iter().any(|check| check.app_id.is_none()));
            let result = evaluate_available_checks(
                &required,
                checks.as_deref().ok(),
                statuses.as_deref().ok(),
            );
            failures = result.failures;
            pending = result.pending;
        }
        let approvals = reviews
            .iter()
            .filter(|r| r["state"] == "APPROVED" && r["submitted_at"].is_string())
            .filter_map(|r| r["id"].as_u64().map(|id| id.to_string()))
            .collect();
        let state = if pr["merged_at"].is_string() {
            "merged"
        } else {
            pr["state"].as_str().context("PR state missing")?
        }
        .to_string();
        let closed_ms = pr["closed_at"].as_str().and_then(utc_ms);
        let (open_threads, threads_unavailable) =
            if wants_threads && state == "open" && self.reads_threads(repository) {
                match self.open_threads(repository, number).await {
                    Ok(threads) => (Some(threads), false),
                    Err(_) => (None, true),
                }
            } else {
                (None, false)
            };
        Ok((
            provider_title(pr["title"].as_str().unwrap_or("Pull request")),
            PullObservation {
                state,
                closed_ms,
                author,
                head_sha: sha,
                head,
                requested_reviewers: requested,
                changes_requested_reviews: changes,
                approved_reviews: approvals,
                failing_required_checks: failures,
                pending_required_checks: pending.clone(),
                required_checks_known: known,
                check_access_error,
                observable_required_checks: if known {
                    required.difference(&pending).cloned().collect()
                } else {
                    BTreeSet::new()
                },
                check_baseline: CheckBaseline::default(),
                open_threads,
                threads_unavailable,
            },
        ))
    }
    /// Fetch outside the Store lock. Only selected repos are searched; explicitly
    /// attached PRs are individually fetched without implicitly watching a repo.
    ///
    /// Whatever has not arrived by `deadline` is left out, so its last
    /// observation stands, and a watch not listed in time reports a timeout.
    pub async fn collect(&self, data: &StateData, deadline: tokio::time::Instant) -> SyncResult {
        let mut targets: BTreeMap<(String, u64), Vec<ProjectTarget>> = BTreeMap::new();
        let mut watches = vec![];
        let mut cut_short = false;
        for watch in &data.artifact_data.watches {
            let path = format!("/repos/{}/pulls?state=open", watch.repository);
            let listing =
                tokio::time::timeout_at(deadline, self.pages(&watch.repository, &path)).await;
            cut_short |= listing.is_err();
            match listing.unwrap_or_else(|_| Err(anyhow::Error::new(HealthCode::Timeout))) {
                Ok(pulls) => {
                    let mut seen = BTreeSet::new();
                    let commented =
                        if watch.counts_for_needs_you && self.reads_threads(&watch.repository) {
                            tokio::time::timeout_at(
                                deadline,
                                self.commented_pulls(&watch.repository, &watch.owner_login),
                            )
                            .await
                            .unwrap_or_default()
                        } else {
                            BTreeSet::new()
                        };
                    for pull in pulls {
                        let Some(number) = pull["number"].as_u64() else {
                            continue;
                        };
                        if !seen.insert(number) {
                            continue;
                        }
                        let authored = pull["user"]["login"]
                            .as_str()
                            .is_some_and(|s| s.eq_ignore_ascii_case(&watch.owner_login));
                        let requested = pull["requested_reviewers"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|u| {
                                u["login"]
                                    .as_str()
                                    .is_some_and(|s| s.eq_ignore_ascii_case(&watch.owner_login))
                            });
                        let reported = data.artifact_data.artifacts.iter().any(|a| matches!(&a.identity,ArtifactIdentity::PullRequest{repository,number:n} if repository==&watch.repository && *n==number) && !a.source_runs.is_empty() && data.artifact_data.attachments.iter().any(|x| x.artifact_id==a.id && x.scope.attribution(data).is_ok_and(|(p,_)|p==watch.project_id)));
                        if authored || requested || reported || commented.contains(&number) {
                            targets
                                .entry((watch.repository.clone(), number))
                                .or_default()
                                .push(ProjectTarget {
                                    project_id: watch.project_id.clone(),
                                    owner_login: watch.owner_login.clone(),
                                    discovered: true,
                                    watch_id: Some(watch.id.clone()),
                                });
                        }
                    }
                    watches.push((
                        watch.identity(),
                        WatchCheck {
                            code: None,
                            credential_configured: Some(
                                self.credential_configured(&watch.repository),
                            ),
                        },
                    ));
                }
                Err(e) => {
                    let credential = self.credential_configured(&watch.repository);
                    watches.push((
                        watch.identity(),
                        WatchCheck {
                            code: Some(classify(&e, credential)),
                            credential_configured: Some(credential),
                        },
                    ))
                }
            }
        }
        for a in &data.artifact_data.artifacts {
            if let ArtifactIdentity::PullRequest { repository, number } = &a.identity {
                let target = targets.entry((repository.clone(), *number)).or_default();
                for attach in data
                    .artifact_data
                    .attachments
                    .iter()
                    .filter(|x| x.artifact_id == a.id && x.active)
                {
                    if let Ok((project, _)) = attach.scope.attribution(data) {
                        let owner = data
                            .artifact_data
                            .watches
                            .iter()
                            .find(|w| w.project_id == project && w.repository == *repository)
                            .map(|w| w.owner_login.clone())
                            .unwrap_or_default();
                        if !target.iter().any(|t| t.project_id == project) {
                            target.push(ProjectTarget {
                                project_id: project.clone(),
                                owner_login: owner,
                                discovered: false,
                                watch_id: data
                                    .artifact_data
                                    .watches
                                    .iter()
                                    .find(|w| {
                                        w.project_id == project && w.repository == *repository
                                    })
                                    .map(|w| w.id.clone()),
                            });
                        }
                    }
                }
                for attention in data
                    .artifact_data
                    .attention
                    .iter()
                    .filter(|item| item.artifact_id == a.id && item.active)
                {
                    if !target.iter().any(|t| t.project_id == attention.project_id) {
                        let owner = data
                            .artifact_data
                            .watches
                            .iter()
                            .find(|w| {
                                w.project_id == attention.project_id && w.repository == *repository
                            })
                            .map(|w| w.owner_login.clone())
                            .unwrap_or_default();
                        target.push(ProjectTarget {
                            project_id: attention.project_id.clone(),
                            owner_login: owner,
                            discovered: false,
                            watch_id: data
                                .artifact_data
                                .watches
                                .iter()
                                .find(|w| {
                                    w.project_id == attention.project_id
                                        && w.repository == *repository
                                })
                                .map(|w| w.id.clone()),
                        });
                    }
                }
            }
        }
        targets.retain(|_, projects| !projects.is_empty());
        let mut queue: Vec<_> = targets.into_iter().collect();
        // Longest unread first, so a sync that runs out of time starves nothing.
        {
            let session = self.session.lock().unwrap();
            queue.sort_by_key(|(pull, _)| session.pulls_fetched.get(pull).copied());
        }
        let mut queue = queue.into_iter();
        let mut fetches = tokio::task::JoinSet::new();
        let mut pulls = vec![];
        loop {
            let free = CONCURRENT_PULLS - fetches.len();
            for ((repository, number), projects) in queue.by_ref().take(free) {
                let client = self.clone();
                let wants_threads = projects
                    .iter()
                    .any(|t| t.watch_id.is_some() && counts(data, t.watch_id.as_ref()));
                fetches.spawn(async move {
                    let (title, observation) =
                        match client.pull(&repository, number, wants_threads).await {
                            Ok((t, o)) => (t, Ok(o)),
                            Err(e) => (String::new(), Err(e.to_string())),
                        };
                    PullUpdate {
                        repository,
                        number,
                        title,
                        observation,
                        projects,
                    }
                });
            }
            let Ok(Some(fetched)) = tokio::time::timeout_at(deadline, fetches.join_next()).await
            else {
                break;
            };
            let fetched = fetched.expect("a pull request fetch panicked");
            self.session.lock().unwrap().pulls_fetched.insert(
                (fetched.repository.clone(), fetched.number),
                tokio::time::Instant::now(),
            );
            pulls.push(fetched);
        }
        cut_short |= !fetches.is_empty() || queue.len() > 0;
        // Completion order varies; new artifacts must not.
        pulls.sort_by(|a, b| (&a.repository, a.number).cmp(&(&b.repository, b.number)));
        SyncResult {
            cut_short,
            pulls,
            watches,
        }
    }
}
fn review_thread(node: &Value) -> Option<ReviewThread> {
    // The viewer's own unsubmitted draft comments are listed too; nobody else sees them.
    let comments: Vec<_> = node["comments"]["nodes"]
        .as_array()?
        .iter()
        .filter(|c| c["state"] != "PENDING")
        .collect();
    let login = |comment: &Value| {
        comment["author"]["login"]
            .as_str()
            .map(str::to_ascii_lowercase)
    };
    let latest = comments.last()?;
    Some(ReviewThread {
        latest_comment: latest["id"].as_str()?.to_owned(),
        latest_author: login(latest).unwrap_or_default(),
        participants: comments.iter().copied().filter_map(login).collect(),
    })
}
fn required_checks(
    protection: Result<Option<Value>>,
    rules: Result<Option<Value>>,
    classic_absent: bool,
    rules_absent: bool,
) -> Result<BTreeSet<RequiredCheckIdentity>> {
    let mut required = BTreeSet::new();
    match protection? {
        Some(policy) => {
            if let Some(checks) = policy.get("checks") {
                for check in checks
                    .as_array()
                    .context("incomplete classic check policy")?
                {
                    required.insert(RequiredCheckIdentity {
                        context: check["context"]
                            .as_str()
                            .context("missing check context")?
                            .into(),
                        app_id: check["app_id"].as_u64(),
                    });
                }
            }
            for context in policy["contexts"]
                .as_array()
                .context("incomplete classic context policy")?
            {
                let context = context.as_str().context("invalid required context")?;
                if !required.iter().any(|check| check.context == context) {
                    required.insert(RequiredCheckIdentity {
                        context: context.into(),
                        app_id: None,
                    });
                }
            }
        }
        None => anyhow::ensure!(classic_absent, "classic policy absence is unverified"),
    }
    match rules? {
        Some(rules) => {
            for rule in rules
                .as_array()
                .context("incomplete ruleset policy")?
                .iter()
                .filter(|r| r["type"] == "required_status_checks")
            {
                for check in rule["parameters"]["required_status_checks"]
                    .as_array()
                    .context("incomplete required ruleset checks")?
                {
                    required.insert(RequiredCheckIdentity {
                        context: check["context"]
                            .as_str()
                            .context("missing rule context")?
                            .into(),
                        app_id: check["integration_id"].as_u64(),
                    });
                }
            }
        }
        None => anyhow::ensure!(rules_absent, "ruleset policy absence is unverified"),
    }
    Ok(required)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckOutcome {
    Pending,
    Passed,
    Failed,
}
struct CheckEvaluation {
    failures: BTreeSet<RequiredCheckIdentity>,
    pending: BTreeSet<RequiredCheckIdentity>,
}
fn run_outcome(run: &Value) -> CheckOutcome {
    if matches!(
        run["status"].as_str(),
        Some("queued" | "in_progress" | "pending")
    ) {
        return CheckOutcome::Pending;
    }
    match run["conclusion"].as_str() {
        Some("success" | "neutral" | "skipped") => CheckOutcome::Passed,
        Some(
            "failure" | "timed_out" | "cancelled" | "action_required" | "startup_failure" | "stale",
        ) => CheckOutcome::Failed,
        _ => CheckOutcome::Pending,
    }
}
fn status_outcome(status: &Value) -> CheckOutcome {
    match status["state"].as_str() {
        Some("success") => CheckOutcome::Passed,
        Some("failure" | "error") => CheckOutcome::Failed,
        _ => CheckOutcome::Pending,
    }
}
#[cfg(test)]
fn evaluate_checks(
    required: &BTreeSet<RequiredCheckIdentity>,
    checks: &[Value],
    statuses: &[Value],
) -> CheckEvaluation {
    evaluate_available_checks(required, Some(checks), Some(statuses))
}
fn evaluate_available_checks(
    required: &BTreeSet<RequiredCheckIdentity>,
    checks: Option<&[Value]>,
    statuses: Option<&[Value]>,
) -> CheckEvaluation {
    let mut result = CheckEvaluation {
        failures: BTreeSet::new(),
        pending: BTreeSet::new(),
    };
    for identity in required {
        let run = checks
            .unwrap_or_default()
            .iter()
            .filter(|check| identity.matches_run(check))
            .max_by_key(|check| check["id"].as_u64().unwrap_or(0));
        let status = statuses
            .unwrap_or_default()
            .iter()
            .filter(|status| identity.matches_status(status))
            .max_by_key(|status| status["id"].as_u64().unwrap_or(0));
        if identity.app_id.is_some() && run.is_none() {
            result.pending.insert(identity.clone());
            continue;
        }
        let outcomes: Vec<_> = run
            .map(run_outcome)
            .into_iter()
            .chain(status.map(status_outcome))
            .collect();
        if outcomes.contains(&CheckOutcome::Failed) {
            result.failures.insert(identity.clone());
        } else if outcomes.is_empty()
            || outcomes.contains(&CheckOutcome::Pending)
            || checks.is_none()
            || (identity.app_id.is_none() && statuses.is_none())
        {
            result.pending.insert(identity.clone());
        }
    }
    result
}
/// Whether the watch behind a target lets its rows into Needs you. A target with no
/// watch has no switch to turn off.
fn counts(data: &StateData, watch_id: Option<&String>) -> bool {
    !data
        .artifact_data
        .watches
        .iter()
        .any(|w| watch_id == Some(&w.id) && !w.counts_for_needs_you)
}
fn target_is_current(data: &StateData, repository: &str, target: &ProjectTarget) -> bool {
    let watch = data
        .artifact_data
        .watches
        .iter()
        .find(|w| w.project_id == target.project_id && w.repository == repository);
    match (&target.watch_id, watch) {
        (Some(id), Some(watch)) => id == &watch.id && target.owner_login == watch.owner_login,
        (None, None) => true,
        _ => false,
    }
}
impl Store {
    pub fn watch_repository(
        &mut self,
        project_id: &str,
        raw: &str,
        owner_login: &str,
        enabled: bool,
    ) -> Result<()> {
        let repo = repository(raw)?;
        anyhow::ensure!(
            self.data.projects.iter().any(|p| p.id == project_id),
            "unknown project"
        );
        anyhow::ensure!(
            !owner_login.is_empty()
                && owner_login.len() <= 100
                && owner_login
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "provide the owner's GitHub login"
        );
        self.artifact_transaction(|s| {
            let owner_login=owner_login.to_ascii_lowercase();
            if enabled && s.data.artifact_data.watches.iter().any(|w|w.project_id==project_id && w.repository==repo && w.owner_login==owner_login) {return Ok(());}
            let affected:BTreeSet<_>=s.data.artifact_data.artifacts.iter().filter(|a|matches!(&a.identity,ArtifactIdentity::PullRequest {repository,..} if repository==&repo)).map(|a|a.id.clone()).collect();
            for item in &mut s.data.artifact_data.attention {
                if item.project_id==project_id && affected.contains(&item.artifact_id) && matches!(item.kind.as_str(),"review_requested"|"reply_awaited"|"changes_requested"|"required_check") {item.active=false;}
            }
            // Changing the login must not turn an owner's off switch back on.
            let counted = s
                .data
                .artifact_data
                .watches
                .iter()
                .find(|w| w.project_id == project_id && w.repository == repo)
                .is_none_or(|w| w.counts_for_needs_you);
            s.data
                .artifact_data
                .watches
                .retain(|w| !(w.project_id == project_id && w.repository == repo));
            if enabled {
                s.data.artifact_data.watches.push(RepositoryWatch {
                    id: watch_id(),
                    project_id: project_id.into(),
                    repository: repo,
                    owner_login,
                    last_sync_ms: None,
                    last_success_ms: None,
                    baselined_artifacts: BTreeSet::new(),
                    check_baselines: BTreeMap::new(),
                    error: None,
                    health_code: None,
                    health_since_ms: None,
                    failed_checks_in_a_row: 0,
failing_since_ms: None,
                    credential_configured: false,
                    checks_unavailable: false,
                    counts_for_needs_you: counted,
                    threads_unavailable: false,
                });
            }
            Ok(())
        })
    }
    /// Keeps observing the watch either way; turning it off clears its rows at once,
    /// and the next refresh brings them back once it is on again.
    pub fn count_watch_for_needs_you(
        &mut self,
        project_id: &str,
        raw: &str,
        counted: bool,
    ) -> Result<()> {
        let repo = repository(raw)?;
        self.artifact_transaction(|s| {
            let watch = s
                .data
                .artifact_data
                .watches
                .iter_mut()
                .find(|w| w.project_id == project_id && w.repository == repo)
                .context("unknown repository watch")?;
            watch.counts_for_needs_you = counted;
            let watch_id = watch.id.clone();
            for item in &mut s.data.artifact_data.attention {
                if !counted
                    && item.provider_watch_id.as_ref() == Some(&watch_id)
                    && matches!(item.kind.as_str(), "review_requested" | "reply_awaited")
                {
                    item.active = false;
                }
            }
            Ok(())
        })
    }
    /// Apply a single add-time check. Observations and baselines are untouched.
    pub fn apply_watch_check(&mut self, identity: &WatchIdentity, check: WatchCheck) -> Result<()> {
        self.artifact_transaction(|s| {
            if let Some(w) = s
                .data
                .artifact_data
                .watches
                .iter_mut()
                .find(|w| w.matches(identity))
            {
                w.apply_check(&check);
            }
            Ok(())
        })
    }
    pub fn apply_github(&mut self, sync: SyncResult) -> Result<()> {
        let cut_short = sync.cut_short;
        self.artifact_transaction(|s| {
            for (identity, check) in sync.watches {
                let unavailable = sync.pulls.iter().any(|update| {
                    update
                        .observation
                        .as_ref()
                        .is_ok_and(|o| !o.checks_readable())
                        && update
                            .projects
                            .iter()
                            .any(|t| t.watch_id.as_deref() == Some(identity.id.as_str()))
                });
                let threads_unavailable = sync.pulls.iter().any(|update| {
                    update
                        .observation
                        .as_ref()
                        .is_ok_and(|o| o.threads_unavailable)
                        && update
                            .projects
                            .iter()
                            .any(|t| t.watch_id.as_deref() == Some(identity.id.as_str()))
                });
                if let Some(w) = s
                    .data
                    .artifact_data
                    .watches
                    .iter_mut()
                    .find(|w| w.matches(&identity))
                {
                    w.last_sync_ms = Some(now_ms());
                    if check.code.is_none() {
                        w.last_success_ms = Some(now_ms());
                        // A partial sync cannot show that checks became readable.
                        w.checks_unavailable = unavailable || (cut_short && w.checks_unavailable);
                        w.threads_unavailable =
                            threads_unavailable || (cut_short && w.threads_unavailable);
                    }
                    w.apply_check(&check);
                }
                if check.code.is_some() {
                    for item in &mut s.data.artifact_data.attention {
                        if item.provider_watch_id.as_deref() == Some(identity.id.as_str()) {
                            item.stale = true;
                        }
                    }
                }
            }
            for mut update in sync.pulls {
                update.title = provider_title(&update.title);
                let had_targets = !update.projects.is_empty();
                let projects: Vec<_> = update
                    .projects
                    .into_iter()
                    .filter(|target| target_is_current(&s.data, &update.repository, target))
                    .collect();
                if had_targets && projects.is_empty() {
                    continue;
                }
                let Ok(id) = s.ensure_artifact(
                    ArtifactReference::Url {
                        url: format!(
                            "https://github.com/{}/pull/{}",
                            update.repository, update.number
                        ),
                    },
                    None,
                    &update.title,
                ) else {
                    // A malformed provider record must not roll back unrelated
                    // PR observations or watch progress in this sync.
                    continue;
                };
                let index = s
                    .data
                    .artifact_data
                    .artifacts
                    .iter()
                    .position(|a| a.id == id)
                    .unwrap();
                let old = s.data.artifact_data.artifacts[index].github.clone();
                let mut current = match update.observation {
                    Ok(o) => o,
                    Err(error) => {
                        s.data.artifact_data.artifacts[index].access =
                            if error.contains("repository moved") {
                                "GitHub repository moved; attach the new PR URL or update its watch"
                                    .into()
                            } else {
                                "GitHub unverified or inaccessible".into()
                            };
                        for item in &mut s.data.artifact_data.attention {
                            if item.artifact_id == id && item.kind != "handoff" {
                                item.stale = true;
                            }
                        }
                        continue;
                    }
                };
                // GitHub drops the head with its repository; the branch stays
                // tied to the pull request so that it detaches with it.
                let threads_read = current.open_threads.is_some();
                if !threads_read {
                    current.open_threads = old.as_ref().and_then(|o| o.open_threads.clone());
                }
                if current.head.is_none() {
                    current.head = old.as_ref().and_then(|o| o.head.clone());
                }
                let mut shared_baseline = old
                    .as_ref()
                    .map(|o| o.check_baseline.clone())
                    .unwrap_or_default();
                shared_baseline.advance(&current);
                current.check_baseline = shared_baseline;
                if !current.required_checks_known {
                    if let Some(old) = &old {
                        current.failing_required_checks = old.failing_required_checks.clone();
                    }
                } else if let Some(old) = &old {
                    current.failing_required_checks.extend(
                        current
                            .pending_required_checks
                            .intersection(&old.failing_required_checks)
                            .cloned(),
                    );
                }
                s.data.artifact_data.artifacts[index].title = update.title;
                s.data.artifact_data.artifacts[index].access = if current.check_access_error {
                    "PR verified; required check access unavailable"
                } else if current.required_checks_known
                    && !current.pending_required_checks.is_empty()
                {
                    "PR verified; required checks pending"
                } else if current.required_checks_known {
                    "Verified"
                } else {
                    "PR verified; required checks unavailable"
                }
                .into();
                for ProjectTarget {
                    project_id: project,
                    owner_login: owner,
                    discovered,
                    watch_id,
                } in projects
                {
                    // Discovery may attach to the selected project, but never alters its watch list.
                    if discovered
                        && !s.data.artifact_data.attachments.iter().any(|a| {
                            a.artifact_id == id
                                && a.scope == AttachmentScope::Project(project.clone())
                        })
                    {
                        s.attach_record(&id, AttachmentScope::Project(project.clone()), "github")?;
                    }
                    let scope = None;
                    let counted = counts(&s.data, watch_id.as_ref());
                    let review_was = old
                        .as_ref()
                        .is_some_and(|o| o.requested_reviewers.contains(&owner));
                    if counted
                        && current.state == "open"
                        && current.requested_reviewers.contains(&owner)
                        && (!review_was
                            || !s.data.artifact_data.attention.iter().any(|a| {
                                a.artifact_id == id
                                    && a.project_id == project
                                    && a.kind == "review_requested"
                                    && a.active
                                    && a.provider_watch_id == watch_id
                            }))
                    {
                        let occurrence = s
                            .data
                            .artifact_data
                            .attention
                            .iter()
                            .filter(|a| {
                                a.artifact_id == id
                                    && a.kind == "review_requested"
                                    && a.project_id == project
                            })
                            .count();
                        s.attend(
                            &id,
                            &project,
                            scope.clone(),
                            None,
                            "review_requested",
                            &format!("review:{occurrence}"),
                        );
                    }
                    for item in &mut s.data.artifact_data.attention {
                        if item.artifact_id == id
                            && item.project_id == project
                            && item.kind == "review_requested"
                            && (!current.requested_reviewers.contains(&owner)
                                || current.state != "open")
                        {
                            item.active = false;
                        }
                    }
                    let awaiting = current.awaiting_reply(&owner);
                    let has_new_reply = old
                        .as_ref()
                        .is_none_or(|o| !awaiting.is_subset(&o.awaiting_reply(&owner)));
                    let waiting = counted
                        && current.state == "open"
                        && !owner.is_empty()
                        && !awaiting.is_empty();
                    let mut listed = false;
                    for item in &mut s.data.artifact_data.attention {
                        if item.artifact_id == id
                            && item.project_id == project
                            && item.kind == "reply_awaited"
                            && item.provider_watch_id == watch_id
                            && item.active
                        {
                            // A row acknowledged from the panel or the queue comes
                            // back for a newer reply.
                            let acked = item.acknowledged_ms.is_some()
                                || s.data
                                    .queue_acks
                                    .contains_key(&format!("artifact-attention:{}", item.id));
                            item.active = waiting && !(has_new_reply && acked);
                            listed = item.active;
                        }
                    }
                    if waiting && !listed {
                        let occurrence = s
                            .data
                            .artifact_data
                            .attention
                            .iter()
                            .filter(|a| {
                                a.artifact_id == id
                                    && a.kind == "reply_awaited"
                                    && a.project_id == project
                            })
                            .count();
                        s.attend(
                            &id,
                            &project,
                            scope.clone(),
                            None,
                            "reply_awaited",
                            &format!("threads:{occurrence}"),
                        );
                    }
                    let initial_observation = watch_id.as_ref().is_some_and(|watch_id| {
                        s.data
                            .artifact_data
                            .watches
                            .iter()
                            .any(|w| &w.id == watch_id && !w.baselined_artifacts.contains(&id))
                    });
                    if !initial_observation && current.author.eq_ignore_ascii_case(&owner) {
                        if let Some(old) = &old {
                            for review in current
                                .changes_requested_reviews
                                .difference(&old.changes_requested_reviews)
                            {
                                s.attend(
                                    &id,
                                    &project,
                                    scope.clone(),
                                    None,
                                    "changes_requested",
                                    &format!("review:{review}"),
                                );
                            }
                        }
                    }
                    let watch = watch_id.as_ref().and_then(|watch_id| {
                        s.data
                            .artifact_data
                            .watches
                            .iter()
                            .find(|w| &w.id == watch_id)
                    });
                    let ready = watch.is_none_or(|w| w.last_success_ms.is_some());
                    let mut check_baseline = match watch {
                        Some(watch) => watch.check_baselines.get(&id).cloned().unwrap_or_default(),
                        None => old
                            .as_ref()
                            .map(|o| o.check_baseline.clone())
                            .unwrap_or_default(),
                    };
                    let failures = if ready {
                        check_baseline.advance(&current)
                    } else {
                        BTreeSet::new()
                    };
                    if current.state == "open" && current.author.eq_ignore_ascii_case(&owner) {
                        for check in failures {
                            let occurrence = s
                                .data
                                .artifact_data
                                .attention
                                .iter()
                                .filter(|a| {
                                    a.artifact_id == id
                                        && a.kind == "required_check"
                                        && a.project_id == project
                                })
                                .count();
                            s.attend(
                                &id,
                                &project,
                                scope.clone(),
                                None,
                                "required_check",
                                &format!("{}:{occurrence}", check.key()),
                            );
                        }
                    }
                    if let Some(watch) = s
                        .data
                        .artifact_data
                        .watches
                        .iter_mut()
                        .find(|w| Some(&w.id) == watch_id.as_ref() && ready)
                    {
                        watch
                            .check_baselines
                            .insert(id.clone(), check_baseline.clone());
                    }
                    if let Some(watch) =
                        s.data.artifact_data.watches.iter_mut().find(|w| {
                            Some(&w.id) == watch_id.as_ref() && w.last_success_ms.is_some()
                        })
                    {
                        watch.baselined_artifacts.insert(id.clone());
                    }
                    for item in &mut s.data.artifact_data.attention {
                        if item.artifact_id == id
                            && item.project_id == project
                            && ((current.state != "open" && item.kind != "handoff")
                                || (item.kind == "required_check"
                                    && item.provider_watch_id == watch_id
                                    && current.required_checks_known
                                    && !current.pending_required_checks.iter().any(|name| {
                                        item.source_key
                                            .rsplit_once(':')
                                            .is_some_and(|(check, _)| check == name.key())
                                    })
                                    && !check_baseline.failing.iter().any(|name| {
                                        item.source_key
                                            .rsplit_once(':')
                                            .is_some_and(|(check, _)| check == name.key())
                                    })))
                        {
                            item.active = false;
                        }
                        if item.artifact_id == id && item.project_id == project {
                            item.stale = item.kind == "reply_awaited" && !threads_read;
                        }
                    }
                }
                s.observe_push_evidence(&update.repository, &current.head_sha, &id);
                s.data.artifact_data.artifacts[index].github = Some(current);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn far_deadline() -> tokio::time::Instant {
        tokio::time::Instant::now() + Duration::from_secs(60)
    }

    #[tokio::test]
    async fn a_sync_out_of_time_resumes_with_the_unread_and_keeps_check_warnings() {
        use axum::{http::Uri, Json, Router};
        async fn fixture(uri: Uri) -> Json<Value> {
            let path = uri.path();
            if path.ends_with("/pulls") {
                let pulls: Vec<_> = (1..=16)
                    .map(|number| serde_json::json!({"number":number,"requested_reviewers":[{"login":"owner"}]}))
                    .collect();
                return Json(serde_json::json!(pulls));
            }
            if path.contains("/pulls/")
                && !path.ends_with("/reviews")
                && !path.ends_with("/comments")
            {
                tokio::time::sleep(Duration::from_millis(1000)).await;
                return Json(serde_json::json!({
                    "state":"open","title":"PR","requested_reviewers":[],
                    "user":{"login":"owner"},"head":{"sha":"abc"},"base":{"ref":"main"}
                }));
            }
            Json(serde_json::json!([]))
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(fixture))
                .await
                .unwrap()
        });
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        s.data.artifact_data.watches[0].checks_unavailable = true;
        let github = GitHub {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base,
            tokens: BTreeMap::new(),
            session: Default::default(),
        };
        let mut read = BTreeSet::new();
        for _ in 0..2 {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(1700);
            let sync = github.collect(&s.data, deadline).await;
            assert!(sync.cut_short);
            read.extend(sync.pulls.iter().map(|p| p.number));
        }
        server.abort();
        assert_eq!(read, (1..=16).collect());
        s.apply_github(SyncResult {
            cut_short: true,
            pulls: vec![],
            watches: vec![(
                s.data.artifact_data.watches[0].identity(),
                WatchCheck {
                    code: None,
                    credential_configured: Some(false),
                },
            )],
        })
        .unwrap();
        assert!(s.data.artifact_data.watches[0].checks_unavailable);
    }

    #[tokio::test]
    async fn a_sync_out_of_time_keeps_what_it_fetched() {
        use axum::{http::Uri, Json, Router};
        const PULLS: u64 = 16;
        async fn fixture(uri: Uri) -> Json<Value> {
            let path = uri.path();
            if path.ends_with("/pulls") {
                let pulls: Vec<_> = (1..=PULLS)
                    .map(|number| serde_json::json!({"number":number,"requested_reviewers":[{"login":"owner"}]}))
                    .collect();
                return Json(serde_json::json!(pulls));
            }
            if path.ends_with("/pulls/1") {
                std::future::pending::<()>().await;
            }
            if path.contains("/pulls/")
                && !path.ends_with("/reviews")
                && !path.ends_with("/comments")
            {
                // One at a time, these alone would outlast the deadline.
                tokio::time::sleep(Duration::from_millis(200)).await;
                return Json(serde_json::json!({
                    "state":"open","title":"PR","requested_reviewers":[],
                    "user":{"login":"owner"},"head":{"sha":"abc"},"base":{"ref":"main"}
                }));
            }
            Json(serde_json::json!([]))
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(fixture))
                .await
                .unwrap()
        });
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        let github = GitHub {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base,
            tokens: BTreeMap::new(),
            session: Default::default(),
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let sync = github.collect(&s.data, deadline).await;
        server.abort();
        assert!(sync.cut_short);
        let numbers: Vec<_> = sync.pulls.iter().map(|p| p.number).collect();
        assert_eq!(numbers, (2..=PULLS).collect::<Vec<_>>());
        assert!(sync.pulls.iter().all(|p| p.observation.is_ok()));
        assert_eq!(sync.watches[0].1.code, None);
    }

    #[test]
    fn github_times_read_as_epoch_milliseconds() {
        assert_eq!(utc_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(utc_ms("2024-02-29T23:59:59Z"), Some(1_709_251_199_000));
        assert_eq!(utc_ms("2026-12-28T12:34:56Z"), Some(1_798_461_296_000));
        for unreadable in [
            "",
            "2026-12-28",
            "2026-13-01T00:00:00Z",
            "1969-12-31T00:00:00Z",
        ] {
            assert_eq!(utc_ms(unreadable), None, "{unreadable}");
        }
    }

    #[test]
    fn the_default_token_file_is_optional_private_and_yields_to_a_named_one() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        assert!(read_tokens(None, dir.path()).unwrap().is_empty());
        let write = |name: &str, owner: &str, mode: u32| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!(r#"{{"{owner}":"token"}}"#)).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        };
        write(TOKENS_FILE, "default-owner", 0o600);
        let found = read_tokens(None, dir.path()).unwrap();
        assert!(found.contains_key("default-owner"));
        let named = write("named.json", "named-owner", 0o600);
        let found = read_tokens(Some(named), dir.path()).unwrap();
        assert_eq!(found.keys().collect::<Vec<_>>(), ["named-owner"]);
        assert!(read_tokens(Some(dir.path().join("absent")), dir.path()).is_err());
        write(TOKENS_FILE, "default-owner", 0o644);
        assert!(read_tokens(None, dir.path()).is_err());
    }

    fn snapshot(requested: bool, reviews: &[&str], failures: &[&str]) -> PullObservation {
        PullObservation {
            state: "open".into(),
            closed_ms: None,
            author: "owner".into(),
            head: None,
            head_sha: "abcd".into(),
            requested_reviewers: if requested {
                BTreeSet::from(["owner".into()])
            } else {
                BTreeSet::new()
            },
            changes_requested_reviews: reviews.iter().map(|s| s.to_string()).collect(),
            failing_required_checks: failures
                .iter()
                .map(|s| RequiredCheckIdentity {
                    context: s.to_string(),
                    app_id: None,
                })
                .collect(),
            approved_reviews: BTreeSet::new(),
            pending_required_checks: BTreeSet::new(),
            required_checks_known: true,
            check_access_error: false,
            observable_required_checks: ["build", "ci", "build:slow"]
                .into_iter()
                .chain(failures.iter().copied())
                .map(|name| RequiredCheckIdentity {
                    context: name.into(),
                    app_id: None,
                })
                .collect(),
            check_baseline: CheckBaseline::default(),
            open_threads: None,
            threads_unavailable: false,
        }
    }
    fn apply(s: &mut Store, project: &str, observation: Result<PullObservation, String>) {
        s.apply_github(SyncResult {
            cut_short: false,
            pulls: vec![PullUpdate {
                repository: "example/repo".into(),
                number: 1,
                title: "PR".into(),
                observation,
                projects: vec![ProjectTarget {
                    project_id: project.into(),
                    owner_login: "owner".into(),
                    discovered: true,
                    watch_id: None,
                }],
            }],
            watches: vec![],
        })
        .unwrap();
    }
    fn threads(latest: &[(&str, &str)]) -> PullObservation {
        let mut seen = snapshot(false, &[], &[]);
        seen.open_threads = Some(
            latest
                .iter()
                .map(|(comment, author)| ReviewThread {
                    latest_comment: comment.to_string(),
                    latest_author: author.to_string(),
                    participants: BTreeSet::from(["owner".into(), author.to_string()]),
                })
                .collect(),
        );
        seen
    }
    fn active_replies(s: &Store) -> Vec<&crate::artifacts::ArtifactAttention> {
        s.data
            .artifact_data
            .attention
            .iter()
            .filter(|a| a.kind == "reply_awaited" && a.active)
            .collect()
    }
    #[test]
    fn a_waiting_thread_is_one_row_that_clears_once_answered_and_returns_after_an_ack() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap().id;
        apply(
            &mut s,
            &p,
            Ok(threads(&[("c1", "reviewer"), ("c2", "bot")])),
        );
        let first = active_replies(&s)[0].id.clone();
        s.acknowledge_artifact(&first).unwrap();
        apply(&mut s, &p, Ok(threads(&[("c1", "reviewer")])));
        assert_eq!(active_replies(&s)[0].id, first, "nothing new was said");
        apply(&mut s, &p, Ok(threads(&[("c3", "reviewer")])));
        let [again] = active_replies(&s)[..] else {
            panic!("one row per pull request")
        };
        assert_ne!(again.id, first);
        assert!(again.acknowledged_ms.is_none());
        let queued = format!("artifact-attention:{}", again.id);
        s.data.queue_acks.insert(queued.clone(), again.created_ms);
        apply(&mut s, &p, Ok(threads(&[("c5", "reviewer")])));
        assert_ne!(
            format!("artifact-attention:{}", active_replies(&s)[0].id),
            queued,
            "a newer reply returns after an Ack in the queue"
        );
        apply(&mut s, &p, Ok(threads(&[("c4", "owner")])));
        assert!(active_replies(&s).is_empty());
    }
    #[test]
    fn a_failed_read_keeps_the_row_and_marks_it_stale() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap().id;
        apply(&mut s, &p, Ok(threads(&[("c1", "reviewer")])));
        apply(&mut s, &p, Err("Could not reach GitHub".into()));
        assert!(active_replies(&s)[0].stale);
        apply(&mut s, &p, Ok(snapshot(false, &[], &[])));
        assert!(active_replies(&s)[0].stale, "threads were not read");
        apply(&mut s, &p, Ok(threads(&[("c1", "reviewer")])));
        assert!(!active_replies(&s)[0].stale);
        assert_eq!(s.data.artifact_data.attention.len(), 1);
    }

    #[tokio::test]
    async fn a_reviewed_pull_request_is_found_by_the_owners_comment_and_its_threads_read() {
        use axum::{http::Uri, Json, Router};
        async fn fixture(uri: Uri) -> Json<Value> {
            let draft =
                || serde_json::json!({"id":"z","state":"PENDING","author":{"login":"owner"}});
            let comment = |id: &str, login: &str| serde_json::json!({"id":id,"state":"SUBMITTED","author":{"login":login}});
            Json(match uri.path() {
                "/repos/example/repo/pulls" => serde_json::json!([{"number":1}]),
                "/repos/example/repo/pulls/comments" => serde_json::json!([{
                    "user":{"login":"Owner"},
                    "pull_request_url":"https://api.github.com/repos/example/repo/pulls/1"
                }]),
                "/repos/example/repo/pulls/1" => {
                    serde_json::json!({"title":"PR","user":{"login":"author"},"head":{"sha":"abcd"},"base":{"ref":"main"},"requested_reviewers":[],"state":"open"})
                }
                "/graphql" => {
                    serde_json::json!({"data":{"repository":{"pullRequest":{"reviewThreads":{
                        "pageInfo":{"hasNextPage":false},
                        "nodes":[
                            {"isResolved":false,"comments":{"nodes":[comment("a","Owner"),comment("b","Author"),draft()]}},
                            {"isResolved":true,"comments":{"nodes":[comment("c","owner"),comment("d","author")]}},
                            {"isResolved":false,"comments":{"nodes":[comment("e","someone")]}},
                        ]
                    }}}}})
                }
                _ => serde_json::json!([]),
            })
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(fixture))
                .await
                .unwrap()
        });
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        let github = GitHub {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base,
            tokens: BTreeMap::new(),
            session: Default::default(),
        };
        let sync = github.collect(&s.data, far_deadline()).await;
        server.abort();
        s.apply_github(sync).unwrap();
        let seen = s.data.artifact_data.artifacts[0].github.as_ref().unwrap();
        assert_eq!(seen.awaiting_reply("owner"), BTreeSet::from(["b"]));
        assert_eq!(active_replies(&s).len(), 1);
    }

    #[test]
    fn a_deleted_fork_does_not_lose_the_pull_request_its_head_branch() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let project = s.create_project("P").unwrap().id;
        let mut seen = snapshot(false, &[], &[]);
        seen.head = Some(PullHead {
            repository: "fork/repo".into(),
            branch: "fix".into(),
        });
        apply(&mut s, &project, Ok(seen.clone()));
        let mut gone = seen.clone();
        gone.state = "merged".into();
        gone.head = None;
        apply(&mut s, &project, Ok(gone));
        let stored = s.data.artifact_data.artifacts[0].github.as_ref().unwrap();
        assert_eq!(stored.head, seen.head);
    }

    #[test]
    fn displayed_owner_keys_select_tokens_and_case_collisions_are_refused() {
        let tokens = tokens_from_bytes(br#"{"My-Org":"private-value"}"#).unwrap();
        assert_eq!(
            tokens.get("my-org").map(String::as_str),
            Some("private-value")
        );
        let error = tokens_from_bytes(br#"{"My-Org":"one","my-org":"two"}"#).unwrap_err();
        assert!(error.to_string().contains("duplicate"));
        assert!(!error.to_string().contains("one"));
        assert!(!error.to_string().contains("two"));
    }
    #[test]
    fn enterprise_managed_owners_can_register_repository_watches() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        s.watch_repository(&p.id, "example/repo", "Alice_Octocorp", true)
            .unwrap();
        assert_eq!(
            s.data.artifact_data.watches[0].owner_login,
            "alice_octocorp"
        );
    }
    #[test]
    fn reopened_pull_requests_restore_pending_review_attention() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        apply(&mut s, &p.id, Ok(snapshot(true, &[], &[])));
        let first = s.data.artifact_data.attention[0].id.clone();
        let mut closed = snapshot(true, &[], &[]);
        closed.state = "closed".into();
        apply(&mut s, &p.id, Ok(closed));
        assert!(s.data.artifact_data.attention.iter().all(|a| !a.active));
        apply(&mut s, &p.id, Ok(snapshot(true, &[], &[])));
        let active: Vec<_> = s
            .data
            .artifact_data
            .attention
            .iter()
            .filter(|a| a.active)
            .collect();
        assert_eq!(active.len(), 1);
        assert_ne!(active[0].id, first);
    }
    #[test]
    fn routine_check_progress_does_not_append_indistinguishable_history_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        apply(&mut s, &p.id, Ok(snapshot(false, &[], &[])));
        let before = s.ledger_events().unwrap().len();
        let mut changed = snapshot(false, &[], &[]);
        changed
            .pending_required_checks
            .insert(RequiredCheckIdentity {
                context: "build".into(),
                app_id: None,
            });
        changed.check_access_error = true;
        changed.head_sha = "next-head".into();
        apply(&mut s, &p.id, Ok(changed));
        let events = s.ledger_events().unwrap();
        assert!(!events[before..].iter().any(|e| e.kind == "github_observed"));
    }
    #[test]
    fn unchanged_github_poll_timestamps_do_not_rewrite_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        let identity = s.data.artifact_data.watches[0].identity();
        s.apply_github(SyncResult {
            cut_short: false,
            pulls: vec![],
            watches: vec![(identity.clone(), WatchCheck::healthy())],
        })
        .unwrap();
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        s.apply_github(SyncResult {
            cut_short: false,
            pulls: vec![],
            watches: vec![(identity, WatchCheck::healthy())],
        })
        .unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before
        );
    }

    #[test]
    fn provider_titles_cannot_poison_other_pull_updates() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let pulls = [(1, "\u{0008}Bad\tTitle"), (2, "Good title"), (3, "\t\n")]
            .into_iter()
            .map(|(number, title)| PullUpdate {
                repository: "example/repo".into(),
                number,
                title: title.into(),
                observation: Ok(snapshot(false, &[], &[])),
                projects: vec![ProjectTarget {
                    project_id: p.id.clone(),
                    owner_login: "owner".into(),
                    discovered: true,
                    watch_id: None,
                }],
            })
            .collect();
        s.apply_github(SyncResult {
            cut_short: false,
            pulls,
            watches: vec![],
        })
        .unwrap();
        let titles: Vec<_> = s
            .data
            .artifact_data
            .artifacts
            .iter()
            .map(|a| a.title.as_str())
            .collect();
        assert_eq!(titles, ["BadTitle", "Good title", "Pull request"]);
    }

    fn check_view(a: Option<&str>, b: Option<&str>, policy_known: bool) -> PullObservation {
        let required = BTreeSet::from([
            RequiredCheckIdentity {
                context: "A".into(),
                app_id: Some(7),
            },
            RequiredCheckIdentity {
                context: "B".into(),
                app_id: Some(8),
            },
        ]);
        let runs: Vec<_> = [("A",7,a),("B",8,b)].into_iter().filter_map(|(name,app,outcome)| outcome.map(|conclusion| serde_json::json!({"id":1,"name":name,"app":{"id":app},"status":if conclusion=="pending" {"in_progress"} else {"completed"},"conclusion":conclusion}))).collect();
        let result = evaluate_checks(&required, &runs, &[]);
        let mut v = snapshot(true, &[], &[]);
        v.required_checks_known = policy_known;
        v.failing_required_checks = if policy_known {
            result.failures
        } else {
            BTreeSet::new()
        };
        v.pending_required_checks = if policy_known {
            result.pending
        } else {
            BTreeSet::new()
        };
        v.observable_required_checks = if policy_known {
            required
                .difference(&v.pending_required_checks)
                .cloned()
                .collect()
        } else {
            BTreeSet::new()
        };
        v
    }
    #[test]
    fn each_check_requires_a_definitive_baseline_across_partial_policy_and_api_failures() {
        let b = RequiredCheckIdentity {
            context: "B".into(),
            app_id: Some(8),
        };
        for policy_known in [false, true] {
            let mut baseline = CheckBaseline::default();
            assert!(baseline
                .advance(&check_view(Some("success"), None, policy_known))
                .is_empty());
            assert!(!baseline.observed.contains(&b));
            // Readable policy is insufficient: pending/missing results cannot baseline B.
            assert!(baseline
                .advance(&check_view(Some("success"), Some("pending"), true))
                .is_empty());
            assert!(!baseline.observed.contains(&b));
            assert!(baseline
                .advance(&check_view(Some("success"), Some("failure"), true))
                .is_empty());
            assert!(baseline.observed.contains(&b));
            assert!(baseline.failing.contains(&b));
            assert!(baseline
                .advance(&check_view(Some("success"), Some("pending"), true))
                .is_empty());
            assert!(baseline
                .advance(&check_view(Some("success"), Some("failure"), true))
                .is_empty());
            assert!(baseline.advance(&check_view(None, None, false)).is_empty());
            assert!(baseline.failing.contains(&b));
            assert!(baseline
                .advance(&check_view(Some("success"), Some("success"), true))
                .is_empty());
            assert_eq!(
                baseline.advance(&check_view(Some("success"), Some("failure"), true)),
                BTreeSet::from([b.clone()])
            );
            // Removing a requirement and later reintroducing it cannot inherit an old baseline.
            let mut removed = check_view(Some("success"), None, true);
            removed.pending_required_checks.clear();
            baseline.advance(&removed);
            assert!(!baseline.observed.contains(&b));
            assert!(baseline
                .advance(&check_view(Some("success"), Some("failure"), true))
                .is_empty());
        }
        // Either API can be unavailable independently. A confirmed status failure
        // still advances A while the app-bound B remains unobservable.
        let a = RequiredCheckIdentity {
            context: "A".into(),
            app_id: None,
        };
        let required = BTreeSet::from([a.clone(), b.clone()]);
        for (checks, statuses, observable) in [
            (
                None,
                Some(vec![
                    serde_json::json!({"id":1,"context":"A","state":"failure"}),
                ]),
                Some(a.clone()),
            ),
            (
                Some(vec![
                    serde_json::json!({"id":1,"name":"B","app":{"id":8},"conclusion":"failure"}),
                ]),
                None,
                Some(b.clone()),
            ),
            (None, None, None),
        ] {
            let result =
                evaluate_available_checks(&required, checks.as_deref(), statuses.as_deref());
            let mut v = snapshot(false, &[], &[]);
            v.observable_required_checks = required.difference(&result.pending).cloned().collect();
            v.pending_required_checks = result.pending;
            v.failing_required_checks = result.failures;
            let mut baseline = CheckBaseline::default();
            assert!(baseline.advance(&v).is_empty());
            assert_eq!(baseline.observed, observable.into_iter().collect());
        }
    }
    #[test]
    fn watches_own_observable_check_baselines_for_shared_prs_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let other = s.create_project("Other").unwrap();
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        s.watch_repository(&other.id, "example/repo", "owner", true)
            .unwrap();
        let observe =
            |s: &mut Store, project: &str, list_error: Option<&str>, view: PullObservation| {
                let w = s
                    .data
                    .artifact_data
                    .watches
                    .iter()
                    .find(|w| w.project_id == project)
                    .unwrap()
                    .clone();
                s.apply_github(SyncResult {
                    cut_short: false,
                    watches: vec![(
                        w.identity(),
                        list_error.map_or_else(WatchCheck::healthy, |_| {
                            WatchCheck::failed(HealthCode::Transport)
                        }),
                    )],
                    pulls: vec![PullUpdate {
                        repository: "example/repo".into(),
                        number: 1,
                        title: "Shared PR".into(),
                        observation: Ok(view),
                        projects: vec![ProjectTarget {
                            project_id: project.into(),
                            owner_login: "owner".into(),
                            discovered: true,
                            watch_id: Some(w.id),
                        }],
                    }],
                })
                .unwrap();
            };
        let count = |s: &Store, project: &str, context: &str| {
            s.data
                .artifact_data
                .attention
                .iter()
                .filter(|item| {
                    item.kind == "required_check"
                        && item.project_id == project
                        && item.source_key.starts_with(
                            &RequiredCheckIdentity {
                                context: context.into(),
                                app_id: Some(if context == "A" { 7 } else { 8 }),
                            }
                            .key(),
                        )
                })
                .count()
        };
        observe(
            &mut s,
            &other.id,
            None,
            check_view(Some("success"), Some("success"), true),
        );
        observe(
            &mut s,
            &other.id,
            None,
            check_view(Some("success"), Some("failure"), true),
        );
        assert_eq!(count(&s, &other.id, "B"), 1);
        // Another watch has seen B fail; this new watch still cannot see B.
        observe(
            &mut s,
            &p.id,
            Some("list inaccessible"),
            check_view(Some("success"), None, true),
        );
        observe(&mut s, &p.id, None, check_view(Some("success"), None, true));
        observe(&mut s, &p.id, None, check_view(Some("failure"), None, true));
        assert_eq!(count(&s, &p.id, "A"), 1);
        assert_eq!(count(&s, &p.id, "B"), 0);
        drop(s);
        let mut s = Store::open(&path).unwrap();
        observe(
            &mut s,
            &other.id,
            None,
            check_view(Some("success"), Some("success"), true),
        );
        observe(
            &mut s,
            &p.id,
            None,
            check_view(Some("failure"), Some("failure"), true),
        );
        assert_eq!(count(&s, &p.id, "B"), 0); // B's first observable failure is its baseline.
        observe(
            &mut s,
            &p.id,
            None,
            check_view(Some("failure"), Some("pending"), true),
        );
        observe(
            &mut s,
            &p.id,
            None,
            check_view(Some("failure"), Some("failure"), true),
        );
        assert_eq!(count(&s, &p.id, "A"), 1);
        assert_eq!(count(&s, &p.id, "B"), 0);
        observe(
            &mut s,
            &p.id,
            None,
            check_view(Some("success"), Some("success"), true),
        );
        drop(s);
        let mut s = Store::open(&path).unwrap();
        observe(
            &mut s,
            &p.id,
            None,
            check_view(Some("failure"), Some("failure"), true),
        );
        assert_eq!(count(&s, &p.id, "A"), 2);
        assert_eq!(count(&s, &p.id, "B"), 1);
        // A new watch cannot inherit the old watch's observable check history.
        s.watch_repository(&p.id, "example/repo", "owner", false)
            .unwrap();
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        observe(
            &mut s,
            &p.id,
            None,
            check_view(Some("failure"), Some("failure"), true),
        );
        assert_eq!(count(&s, &p.id, "A"), 2);
        assert_eq!(count(&s, &p.id, "B"), 1);
        assert!(s
            .data
            .artifact_data
            .attention
            .iter()
            .filter(|a| a.kind == "required_check" && a.project_id == p.id)
            .all(|a| !a.active));
    }
    #[test]
    fn confirmed_checks_progress_independently_of_other_pending_producers() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let a = RequiredCheckIdentity {
            context: "A".into(),
            app_id: Some(7),
        };
        let b = RequiredCheckIdentity {
            context: "B".into(),
            app_id: Some(8),
        };
        let required = BTreeSet::from([a.clone(), b.clone()]);
        let run = |name: &str, app, conclusion: &str| serde_json::json!({"id":1,"name":name,"app":{"id":app},"conclusion":conclusion});
        let view = |checks: Vec<Value>| {
            let e = evaluate_checks(&required, &checks, &[]);
            let mut v = snapshot(false, &[], &[]);
            v.observable_required_checks = required.difference(&e.pending).cloned().collect();
            v.failing_required_checks = e.failures;
            v.pending_required_checks = e.pending;
            v
        };
        apply(&mut s, &p.id, Ok(view(vec![run("A", 7, "success")])));
        apply(
            &mut s,
            &p.id,
            Ok(view(vec![run("A", 7, "failure"), run("B", 99, "success")])),
        );
        assert_eq!(s.data.artifact_data.attention.len(), 1);
        let first = s.data.artifact_data.attention[0].id.clone();
        assert!(s.data.artifact_data.attention[0].active);
        // B remains unknown, while A can definitively recover and fail again.
        apply(&mut s, &p.id, Ok(view(vec![run("A", 7, "success")])));
        assert!(!s.data.artifact_data.attention[0].active);
        apply(&mut s, &p.id, Ok(view(vec![run("A", 7, "failure")])));
        assert_eq!(s.data.artifact_data.attention.len(), 2);
        assert_ne!(s.data.artifact_data.attention[1].id, first);
        // Both checks pending: preserve A without synthesizing a new occurrence.
        apply(&mut s, &p.id, Ok(view(vec![])));
        assert!(s.data.artifact_data.attention[1].active);
        apply(&mut s, &p.id, Ok(view(vec![run("A", 7, "failure")])));
        assert_eq!(s.data.artifact_data.attention.len(), 2);
        let legacy = RequiredCheckIdentity {
            context: "legacy".into(),
            app_id: None,
        };
        let e = evaluate_available_checks(
            &BTreeSet::from([a.clone(), legacy.clone()]),
            None,
            Some(&[serde_json::json!({"context":"legacy","state":"failure"})]),
        );
        assert!(e.failures.contains(&legacy));
        assert!(e.pending.contains(&a));
        let e = evaluate_available_checks(&required, Some(&[run("A", 7, "success")]), None);
        assert!(e.pending.contains(&b));
        assert!(!e.pending.contains(&a));
    }
    #[test]
    fn inaccessible_new_watch_does_not_consume_shared_pr_or_per_pull_baselines() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        apply(&mut s, &p.id, Ok(snapshot(false, &[], &[])));
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        let sync = |s: &mut Store, error: Option<&str>, view: Result<PullObservation, String>| {
            let w = s.data.artifact_data.watches[0].clone();
            s.apply_github(SyncResult {
                cut_short: false,
                watches: vec![(
                    w.identity(),
                    error.map_or_else(WatchCheck::healthy, |_| {
                        WatchCheck::failed(HealthCode::Transport)
                    }),
                )],
                pulls: vec![PullUpdate {
                    repository: "example/repo".into(),
                    number: 1,
                    title: "PR".into(),
                    observation: view,
                    projects: vec![ProjectTarget {
                        project_id: p.id.clone(),
                        owner_login: "owner".into(),
                        discovered: true,
                        watch_id: Some(w.id),
                    }],
                }],
            })
            .unwrap();
        };
        sync(
            &mut s,
            Some("repo unavailable"),
            Ok(snapshot(true, &["old-review"], &["build"])),
        );
        assert!(s.data.artifact_data.watches[0].last_sync_ms.is_some());
        assert!(s.data.artifact_data.watches[0].last_success_ms.is_none());
        assert!(s.data.artifact_data.watches[0]
            .baselined_artifacts
            .is_empty());
        assert_eq!(s.data.artifact_data.attention.len(), 1);
        assert_eq!(s.data.artifact_data.attention[0].kind, "review_requested");
        sync(&mut s, None, Err("individual PR unavailable".into()));
        assert!(s.data.artifact_data.watches[0]
            .baselined_artifacts
            .is_empty());
        drop(s);
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        sync(
            &mut s,
            None,
            Ok(snapshot(
                true,
                &["old-review", "historical-review"],
                &["build", "historical-check"],
            )),
        );
        assert_eq!(s.data.artifact_data.attention.len(), 1);
        assert_eq!(s.data.artifact_data.watches[0].baselined_artifacts.len(), 1);
        sync(
            &mut s,
            None,
            Ok(snapshot(
                true,
                &["old-review", "historical-review", "new-review"],
                &["build", "historical-check", "new-check"],
            )),
        );
        assert_eq!(
            s.data
                .artifact_data
                .attention
                .iter()
                .filter(|a| a.kind == "changes_requested")
                .count(),
            1
        );
        assert!(s
            .data
            .artifact_data
            .attention
            .iter()
            .all(|a| a.kind != "required_check"));
        let mut recovered = snapshot(
            true,
            &["old-review", "historical-review", "new-review"],
            &["build", "historical-check"],
        );
        recovered
            .observable_required_checks
            .insert(RequiredCheckIdentity {
                context: "new-check".into(),
                app_id: None,
            });
        sync(&mut s, None, Ok(recovered));
        sync(
            &mut s,
            None,
            Ok(snapshot(
                true,
                &["old-review", "historical-review", "new-review"],
                &["build", "historical-check", "new-check"],
            )),
        );
        assert_eq!(
            s.data
                .artifact_data
                .attention
                .iter()
                .filter(|a| a.kind == "required_check")
                .count(),
            1
        );
    }
    #[test]
    fn stale_watch_owner_results_cannot_mutate_new_watch_state_or_attention() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        let old = s.data.artifact_data.watches[0].clone();
        s.watch_repository(&p.id, "example/repo", "newowner", true)
            .unwrap();
        let new_id = s.data.artifact_data.watches[0].id.clone();
        let stale = || SyncResult {
            cut_short: false,
            watches: vec![(old.identity(), WatchCheck::healthy())],
            pulls: vec![PullUpdate {
                repository: old.repository.clone(),
                number: 1,
                title: "Old owner's PR".into(),
                observation: Ok(snapshot(true, &[], &[])),
                projects: vec![ProjectTarget {
                    project_id: p.id.clone(),
                    owner_login: old.owner_login.clone(),
                    discovered: true,
                    watch_id: Some(old.id.clone()),
                }],
            }],
        };
        s.apply_github(stale()).unwrap();
        assert_eq!(s.data.artifact_data.watches[0].id, new_id);
        assert!(s.data.artifact_data.watches[0].last_sync_ms.is_none());
        assert!(s.data.artifact_data.artifacts.is_empty());
        assert!(s.data.artifact_data.attention.is_empty());
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        s.apply_github(stale()).unwrap();
        assert!(s.data.artifact_data.artifacts.is_empty());
        assert!(s.data.artifact_data.watches[0].last_sync_ms.is_none());
    }
    #[test]
    fn reviewer_only_changes_do_not_repeat_ledger_observations() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        let project = store.create_project("P").unwrap();
        apply(&mut store, &project.id, Ok(snapshot(false, &[], &[])));
        let before = store.ledger_events().unwrap().len();
        let mut changed = snapshot(false, &[], &[]);
        changed.requested_reviewers.insert("reviewer".into());
        apply(&mut store, &project.id, Ok(changed));
        assert!(store.ledger_events().unwrap()[before..]
            .iter()
            .all(|event| event.kind != "github_observed"));
    }

    #[test]
    fn approvals_update_same_head_artifact_and_ledger_without_creating_attention() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        apply(&mut s, &p.id, Ok(snapshot(false, &[], &[])));
        let before = s.ledger_events().unwrap().len();
        let mut approved = snapshot(false, &[], &[]);
        approved.approved_reviews.insert("approval-12".into());
        apply(&mut s, &p.id, Ok(approved));
        assert!(s.data.artifact_data.artifacts[0]
            .github
            .as_ref()
            .unwrap()
            .approved_reviews
            .contains("approval-12"));
        assert!(s.data.artifact_data.attention.is_empty());
        let events = s.ledger_events().unwrap();
        assert!(events[before..]
            .iter()
            .any(|e| e.kind == "github_observed"
                && e.outcome.as_deref() == Some("open; approvals=1")));
    }
    #[tokio::test]
    async fn http_date_retry_after_preserves_the_reported_reset_time() {
        use axum::{http::StatusCode, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().fallback(|| async {
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        [("retry-after", "Thu, 01 Jan 2099 00:00:00 GMT")],
                        "limited",
                    )
                }),
            )
            .await
            .unwrap()
        });
        let github = GitHub {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base,
            tokens: BTreeMap::new(),
            session: Default::default(),
        };
        let error = github.get("example/repo", "/pr").await.unwrap_err();
        server.abort();
        assert_eq!(
            error.downcast_ref::<HealthCode>(),
            Some(&HealthCode::RateLimited)
        );
        let until = *github
            .session
            .lock()
            .unwrap()
            .limited
            .values()
            .next()
            .unwrap();
        assert!(
            until > 4_000_000_000,
            "HTTP-date Retry-After was ignored: {until}"
        );
    }

    #[tokio::test]
    async fn conditional_github_requests_reuse_the_cached_body_on_not_modified() {
        use axum::{
            extract::State,
            http::{HeaderMap, StatusCode},
            response::IntoResponse,
            Json, Router,
        };
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let conditional = Arc::new(AtomicUsize::new(0));
        let count = conditional.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new()
                    .fallback(
                        |State(count): State<Arc<AtomicUsize>>, headers: HeaderMap| async move {
                            if headers
                                .get("if-none-match")
                                .is_some_and(|h| h == "\"version-1\"")
                            {
                                count.fetch_add(1, Ordering::SeqCst);
                                StatusCode::NOT_MODIFIED.into_response()
                            } else {
                                (
                                    [(axum::http::header::ETAG, "\"version-1\"")],
                                    Json(serde_json::json!({"state":"open"})),
                                )
                                    .into_response()
                            }
                        },
                    )
                    .with_state(count),
            )
            .await
            .unwrap()
        });
        let first = GitHub {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base: base.clone(),
            tokens: BTreeMap::new(),
            session: Default::default(),
        };
        let initial = first.get("example/repo", "/pr").await.unwrap();
        let next = GitHub {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base,
            tokens: BTreeMap::new(),
            session: first.session.clone(),
        };
        assert_eq!(next.get("example/repo", "/pr").await.unwrap(), initial);
        server.abort();
        assert_eq!(
            conditional.load(Ordering::SeqCst),
            1,
            "next poll did not send If-None-Match"
        );
    }

    #[tokio::test]
    async fn rate_limited_credentials_stop_requests_until_the_reported_reset() {
        use axum::{extract::State, http::StatusCode, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new()
                    .fallback(|State(calls): State<Arc<AtomicUsize>>| async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::FORBIDDEN,
                            [("retry-after", "60"), ("x-ratelimit-remaining", "0")],
                            "rate limited",
                        )
                    })
                    .with_state(count),
            )
            .await
            .unwrap()
        });
        let github = GitHub {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base,
            tokens: BTreeMap::new(),
            session: Default::default(),
        };
        let first = github
            .get("example/repo", "/first")
            .await
            .unwrap_err()
            .to_string();
        let second = github
            .get("example/other", "/second")
            .await
            .unwrap_err()
            .to_string();
        server.abort();
        assert!(first.contains("rate limited"), "{first}");
        assert!(second.contains("rate limited"), "{second}");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "rate-limited credentials kept making requests"
        );
    }

    #[tokio::test]
    async fn not_modified_with_exhausted_quota_serves_the_cache_and_secondary_limits_back_off() {
        use axum::{
            http::{HeaderMap, StatusCode},
            Router,
        };
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let secondary_calls = Arc::new(AtomicUsize::new(0));
        let counter = secondary_calls.clone();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().fallback(move |uri: axum::http::Uri, headers: HeaderMap| {
                    let counter = counter.clone();
                    async move {
                        if uri.path() == "/secondary" {
                            counter.fetch_add(1, Ordering::SeqCst);
                            return (
                                StatusCode::FORBIDDEN,
                                [("content-type", "application/json")],
                                r#"{"message":"You have exceeded a secondary rate limit."}"#
                                    .to_string(),
                            );
                        }
                        if headers.contains_key("if-none-match") {
                            return (
                                StatusCode::NOT_MODIFIED,
                                [("x-ratelimit-remaining", "0")],
                                String::new(),
                            );
                        }
                        (
                            StatusCode::OK,
                            [("etag", "\"v1\"")],
                            r#"{"ok":true}"#.to_string(),
                        )
                    }
                }),
            )
            .await
            .unwrap()
        });
        let github = GitHub {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base,
            tokens: BTreeMap::new(),
            session: Default::default(),
        };
        assert_eq!(
            github.get("example/repo", "/cached").await.unwrap()["ok"],
            true
        );
        assert_eq!(
            github.get("example/repo", "/cached").await.unwrap()["ok"],
            true
        );
        let github2 = GitHub {
            session: Default::default(),
            client: github.client.clone(),
            base: github.base.clone(),
            tokens: BTreeMap::new(),
        };
        let first = github2
            .get("example/repo", "/secondary")
            .await
            .unwrap_err()
            .to_string();
        let second = github2
            .get("example/repo", "/secondary")
            .await
            .unwrap_err()
            .to_string();
        server.abort();
        assert!(first.contains("rate limited"), "{first}");
        assert!(second.contains("rate limited"), "{second}");
        assert_eq!(secondary_calls.load(Ordering::SeqCst), 1);
    }

    fn blank_watch() -> RepositoryWatch {
        RepositoryWatch {
            id: "watch_x".into(),
            project_id: "prj".into(),
            repository: "example/repo".into(),
            owner_login: "owner".into(),
            last_sync_ms: None,
            last_success_ms: None,
            baselined_artifacts: BTreeSet::new(),
            check_baselines: BTreeMap::new(),
            error: None,
            health_code: None,
            health_since_ms: None,
            failed_checks_in_a_row: 0,
            failing_since_ms: None,
            credential_configured: false,
            checks_unavailable: false,
            counts_for_needs_you: true,
            threads_unavailable: false,
        }
    }

    #[test]
    fn failing_checks_in_a_row_stop_counting_at_the_threshold_and_reset_on_recovery() {
        let mut watch = blank_watch();
        let counts: Vec<u8> = (0..5)
            .map(|_| {
                watch.apply_check(&WatchCheck::failed(HealthCode::RateLimited));
                watch.failed_checks_in_a_row
            })
            .collect();
        assert_eq!(counts, [1, 2, 3, 3, 3]);
        watch.apply_check(&WatchCheck::healthy());
        assert_eq!(watch.failed_checks_in_a_row, 0);
    }

    #[test]
    fn a_failing_streak_keeps_its_start_across_codes_and_ends_on_recovery() {
        let mut watch = blank_watch();
        watch.apply_check(&WatchCheck::failed(HealthCode::Timeout));
        let began = watch
            .failing_since_ms
            .expect("a failing check starts the streak");
        watch.failing_since_ms = Some(began - 1_000);
        watch.apply_check(&WatchCheck::failed(HealthCode::Transport));
        assert_eq!(watch.failing_since_ms, Some(began - 1_000));
        watch.apply_check(&WatchCheck::healthy());
        assert_eq!(watch.failing_since_ms, None);
    }

    /// Synthetic proof: every typed code, with and without a configured
    /// credential, then recovery. Tokens are injected; loopback never gets one.
    #[tokio::test]
    async fn health_codes_are_fixed_per_state_and_recover() {
        use axum::{extract::State, http::StatusCode, response::IntoResponse, Router};
        use std::sync::{Arc, Mutex};
        type Mode = Arc<Mutex<(u16, Vec<(&'static str, String)>)>>;
        let mode: Mode = Default::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let served = mode.clone();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new()
                    .fallback(|State(mode): State<Mode>| async move {
                        let (status, headers) = mode.lock().unwrap().clone();
                        let mut response =
                            (StatusCode::from_u16(status).unwrap(), "RAW_BODY_SECRET")
                                .into_response();
                        for (name, value) in headers {
                            response.headers_mut().insert(name, value.parse().unwrap());
                        }
                        if status == 200 {
                            *response.body_mut() = axum::body::Body::from("[]");
                        }
                        response
                    })
                    .with_state(served),
            )
            .await
            .unwrap()
        });
        let watch = |tokens: bool| {
            let github = GitHub {
                client: reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_millis(500))
                    .build()
                    .unwrap(),
                base: base.clone(),
                tokens: if tokens {
                    BTreeMap::from([("example".to_string(), "TOKEN_MUST_NOT_APPEAR".to_string())])
                } else {
                    BTreeMap::new()
                },
                session: Default::default(),
            };
            let watch = blank_watch();
            (github, watch)
        };
        let reset = (now_ms() / 1000 + 3600).to_string();
        type Case<'a> = (
            &'a str,
            u16,
            Vec<(&'static str, String)>,
            HealthCode,
            HealthCode,
        );
        let cases: [Case; 8] = [
            (
                "401",
                401,
                vec![],
                HealthCode::CredentialRejected,
                HealthCode::NoCredential,
            ),
            (
                "403",
                403,
                vec![],
                HealthCode::InsufficientAccess,
                HealthCode::NoCredential,
            ),
            (
                "404",
                404,
                vec![],
                HealthCode::Inaccessible,
                HealthCode::NoCredential,
            ),
            (
                "403 rate limit header",
                403,
                vec![
                    ("x-ratelimit-remaining", "0".into()),
                    ("x-ratelimit-reset", reset.clone()),
                ],
                HealthCode::RateLimited,
                HealthCode::RateLimited,
            ),
            (
                "429",
                429,
                vec![("retry-after", "60".into())],
                HealthCode::RateLimited,
                HealthCode::RateLimited,
            ),
            (
                "500",
                500,
                vec![],
                HealthCode::Transport,
                HealthCode::Transport,
            ),
            (
                "418",
                418,
                vec![],
                HealthCode::Unexpected,
                HealthCode::Unexpected,
            ),
            (
                "moved",
                301,
                vec![("location", "https://other.example/x".into())],
                HealthCode::Moved,
                HealthCode::Moved,
            ),
        ];
        for (name, status, headers, with_token, without_token) in cases {
            for (tokens, expected) in [(true, with_token), (false, without_token)] {
                *mode.lock().unwrap() = (status, headers.clone());
                let (github, watch) = watch(tokens);
                let check = github.check_watch(&watch).await;
                assert_eq!(check.code, Some(expected), "{name} tokens={tokens}");
                assert_eq!(check.credential_configured, Some(tokens));
                let message = check.code.unwrap().message();
                assert!(!message.contains("SECRET") && !message.contains("TOKEN"));
                // Recovery on the same client and session.
                *mode.lock().unwrap() = (200, vec![]);
                github.session.lock().unwrap().limited.clear();
                assert_eq!(
                    github.check_watch(&watch).await.code,
                    None,
                    "{name} recovery tokens={tokens}"
                );
            }
        }
        // Timeout: a server that outlives the client's deadline.
        server.abort();
        let slow = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow_base = format!("http://{}", slow.local_addr().unwrap());
        let hold = tokio::spawn(async move {
            let mut held = vec![];
            while let Ok((stream, _)) = slow.accept().await {
                held.push(stream);
            }
        });
        let (mut github, watch) = watch(true);
        github.base = slow_base;
        assert_eq!(
            github.check_watch(&watch).await.code,
            Some(HealthCode::Timeout)
        );
        hold.abort();
        // Transport: nothing is listening.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        github.base = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        assert_eq!(
            github.check_watch(&watch).await.code,
            Some(HealthCode::Transport)
        );
    }

    #[test]
    fn checks_unavailable_is_watch_level_and_never_needs_you() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        let w = s.data.artifact_data.watches[0].clone();
        let mut observation = snapshot(false, &[], &[]);
        observation.required_checks_known = false;
        s.apply_github(SyncResult {
            cut_short: false,
            watches: vec![(w.identity(), WatchCheck::healthy())],
            pulls: vec![PullUpdate {
                repository: "example/repo".into(),
                number: 1,
                title: "PR".into(),
                observation: Ok(observation),
                projects: vec![ProjectTarget {
                    project_id: p.id.clone(),
                    owner_login: "owner".into(),
                    discovered: true,
                    watch_id: Some(w.id.clone()),
                }],
            }],
        })
        .unwrap();
        let watch = &s.data.artifact_data.watches[0];
        assert!(watch.checks_unavailable);
        assert_eq!(watch.health_code, None);
        assert!(s.data.artifact_data.attention.iter().all(|a| !a.active));
    }

    #[test]
    fn a_failing_watch_drops_its_checks_unavailable_note() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        s.data.artifact_data.watches[0].checks_unavailable = true;
        let w = s.data.artifact_data.watches[0].clone();
        s.apply_github(SyncResult {
            cut_short: false,
            watches: vec![(w.identity(), WatchCheck::failed(HealthCode::Transport))],
            pulls: vec![],
        })
        .unwrap();
        assert!(!s.data.artifact_data.watches[0].checks_unavailable);
    }

    #[tokio::test]
    async fn answered_but_unexpected_responses_are_not_reported_as_unreachable() {
        use axum::{http::StatusCode, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().fallback(|| async { (StatusCode::IM_A_TEAPOT, "RAW_BODY_SECRET") }),
            )
            .await
            .unwrap()
        });
        let github = GitHub {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base,
            tokens: BTreeMap::new(),
            session: Default::default(),
        };
        let error = github.get("example/repo", "/x").await.unwrap_err();
        server.abort();
        let code = classify(&error, false);
        assert_ne!(code.as_str(), "transport");
        assert_eq!(code.as_str(), "unexpected");
        assert!(!code.message().contains("reach"));
    }

    #[tokio::test]
    async fn moved_repositories_offer_a_new_url_hint_without_following_redirects() {
        use axum::{
            http::{header, StatusCode},
            Router,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().fallback(|| async {
                    (
                        StatusCode::MOVED_PERMANENTLY,
                        [(header::LOCATION, "https://other.example/private")],
                        "moved",
                    )
                }),
            )
            .await
            .unwrap()
        });
        let github = GitHub {
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            base,
            tokens: BTreeMap::new(),
            session: Default::default(),
        };
        let error = github
            .get("example/repo", "/repos/example/repo/pulls/1")
            .await
            .unwrap_err()
            .to_string();
        server.abort();
        assert!(error.contains("repository moved"), "{error}");
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        apply(&mut s, &p.id, Err(error));
        assert!(s.data.artifact_data.artifacts[0]
            .access
            .contains("attach the new PR URL"));
    }

    #[tokio::test]
    async fn repeated_pull_on_a_pagination_boundary_has_one_watch_target() {
        use axum::{http::Uri, Json, Router};
        async fn fixture(uri: Uri) -> Json<Value> {
            if uri.path().ends_with("/pulls") {
                let pulls = if uri.query().is_some_and(|q| q.contains("page=2")) {
                    vec![
                        serde_json::json!({"number":100,"requested_reviewers":[{"login":"owner"}]}),
                    ]
                } else {
                    (1..=100).map(|number| serde_json::json!({"number":number,"requested_reviewers":if number == 100 {vec![serde_json::json!({"login":"owner"})]} else {vec![]}})).collect()
                };
                Json(serde_json::json!(pulls))
            } else {
                Json(serde_json::json!({}))
            }
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(fixture))
                .await
                .unwrap()
        });
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        let github = GitHub {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base,
            tokens: BTreeMap::new(),
            session: Default::default(),
        };
        let sync = github.collect(&s.data, far_deadline()).await;
        server.abort();
        assert_eq!(sync.pulls.len(), 1);
        assert_eq!(sync.pulls[0].number, 100);
        assert_eq!(
            sync.pulls[0].projects.len(),
            1,
            "one watch must not create duplicate review occurrences"
        );
    }

    #[tokio::test]
    async fn detached_prs_without_active_attention_are_not_polled() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        s.ensure_artifact(
            ArtifactReference::Url {
                url: "https://github.com/example/repo/pull/1".into(),
            },
            None,
            "Merged PR",
        )
        .unwrap();
        let mut merged = snapshot(false, &[], &[]);
        merged.state = "merged".into();
        s.data.artifact_data.artifacts[0].github = Some(merged);
        let client = GitHub {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base: "http://127.0.0.1:9".into(),
            tokens: BTreeMap::new(),
            session: Default::default(),
        };
        let sync = client.collect(&s.data, far_deadline()).await;
        assert!(
            sync.pulls.is_empty(),
            "unattached historical PRs must not produce poll requests"
        );
    }

    #[tokio::test]
    async fn incomplete_policy_and_wrong_check_producers_never_clear_or_create_failures() {
        use axum::{
            extract::State,
            http::{StatusCode, Uri},
            response::IntoResponse,
            Json, Router,
        };
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        async fn fixture(
            State(case): State<Arc<AtomicUsize>>,
            uri: Uri,
        ) -> axum::response::Response {
            let case = case.load(Ordering::SeqCst);
            let path = uri.path();
            let mut status = StatusCode::OK;
            let body = if path.ends_with("/reviews") {
                serde_json::json!([])
            } else if path.ends_with("/pulls/1") {
                serde_json::json!({"title":"PR","user":{"login":"owner"},"head":{"sha":"abcd"},"base":{"ref":"main"},"requested_reviewers":[],"state":"open","merged_at":null})
            } else if path.ends_with("/protection/required_status_checks") {
                if case == 1 {
                    status = StatusCode::FORBIDDEN;
                    serde_json::json!({})
                } else if case == 3 || case == 4 || case == 13 {
                    status = StatusCode::NOT_FOUND;
                    serde_json::json!({})
                } else if case == 8 || case == 9 || case == 11 || case == 12 {
                    serde_json::json!({"contexts":[],"checks":[]})
                } else {
                    serde_json::json!({"contexts":["build"],"checks":[{"context":"build","app_id":7}]})
                }
            } else if path.contains("/rules/branches/") {
                if case == 2 {
                    status = StatusCode::FORBIDDEN;
                    serde_json::json!({})
                } else if case == 11 || case == 12 {
                    if uri.query().is_some_and(|q| q.contains("page=2")) {
                        if case == 12 {
                            status = StatusCode::FORBIDDEN;
                            serde_json::json!({})
                        } else {
                            serde_json::json!([{"type":"required_status_checks","parameters":{"required_status_checks":[{"context":"build","integration_id":7}]}}])
                        }
                    } else {
                        serde_json::json!(vec![serde_json::json!({"type":"non_status_rule"}); 100])
                    }
                } else if case == 8 || case == 9 || case == 13 {
                    serde_json::json!([{"type":"required_status_checks","parameters":{"required_status_checks":[{"context":"build","integration_id":if case==9 {8}else{7}}]}}])
                } else {
                    serde_json::json!([])
                }
            } else if path.ends_with("/branches/main") {
                if case == 13 {
                    serde_json::json!({"protected":true,"protection":{"enabled":false}})
                } else {
                    serde_json::json!({"protected":case!=3})
                }
            } else if path.ends_with("/check-runs") {
                if case == 10 {
                    status = StatusCode::FORBIDDEN;
                    serde_json::json!({})
                } else if case == 5 {
                    serde_json::json!({"check_runs":[{"id":99,"name":"build","app":{"id":8},"conclusion":"failure"}]})
                } else if case == 6 || case == 8 || case == 9 {
                    serde_json::json!({"check_runs":[{"id":1,"name":"build","app":{"id":7},"conclusion":"failure"},{"id":2,"name":"build","app":{"id":7},"conclusion":"success"},{"id":99,"name":"build","app":{"id":8},"conclusion":"failure"}]})
                } else {
                    serde_json::json!({"check_runs":[{"id":1,"name":"build","app":{"id":7},"conclusion":"failure"}]})
                }
            } else if path.ends_with("/status") {
                serde_json::json!({"statuses":[{"id":999,"context":"build","creator":{"id":8},"state":"failure"}]})
            } else {
                status = StatusCode::NOT_FOUND;
                serde_json::json!({})
            };
            (status, Json(body)).into_response()
        }
        let case = Arc::new(AtomicUsize::new(6));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new()
            .fallback(axum::routing::get(fixture))
            .with_state(case.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = GitHub {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base: format!("http://{address}"),
            tokens: BTreeMap::new(),
            session: Default::default(),
        };
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let initial = client.pull("example/repo", 1, false).await.unwrap().1;
        assert!(initial.required_checks_known);
        assert!(initial.failing_required_checks.is_empty());
        apply(&mut s, &p.id, Ok(initial));
        case.store(0, Ordering::SeqCst);
        apply(
            &mut s,
            &p.id,
            Ok(client.pull("example/repo", 1, false).await.unwrap().1),
        );
        assert_eq!(
            s.data
                .artifact_data
                .attention
                .iter()
                .filter(|a| a.active)
                .count(),
            1
        );
        for unavailable in [1, 2, 4, 5, 10] {
            case.store(unavailable, Ordering::SeqCst);
            let observed = client.pull("example/repo", 1, false).await.unwrap().1;
            assert_eq!(
                observed.required_checks_known,
                unavailable == 5 || unavailable == 10,
                "case {unavailable}"
            );
            assert_eq!(observed.check_access_error, unavailable == 10);
            apply(&mut s, &p.id, Ok(observed));
            assert_eq!(
                s.data
                    .artifact_data
                    .attention
                    .iter()
                    .filter(|a| a.active)
                    .count(),
                1
            );
        }
        for recovery in [3, 6, 8] {
            case.store(recovery, Ordering::SeqCst);
            let observed = client.pull("example/repo", 1, false).await.unwrap().1;
            assert!(observed.required_checks_known);
            assert!(observed.failing_required_checks.is_empty());
            apply(&mut s, &p.id, Ok(observed));
            assert!(s.data.artifact_data.attention.iter().all(|a| !a.active));
        }
        case.store(9, Ordering::SeqCst);
        let observed = client.pull("example/repo", 1, false).await.unwrap().1;
        assert!(observed
            .failing_required_checks
            .contains(&RequiredCheckIdentity {
                context: "build".into(),
                app_id: Some(8)
            }));
        case.store(13, Ordering::SeqCst);
        let observed = client.pull("example/repo", 1, false).await.unwrap().1;
        assert!(
            observed.required_checks_known,
            "ruleset-only protected branches expose their required checks"
        );
        assert_eq!(observed.failing_required_checks.len(), 1);
        case.store(11, Ordering::SeqCst);
        let observed = client.pull("example/repo", 1, false).await.unwrap().1;
        assert!(observed.required_checks_known);
        assert_eq!(
            observed.failing_required_checks.len(),
            1,
            "required rule on page two must be observed"
        );
        case.store(12, Ordering::SeqCst);
        let observed = client.pull("example/repo", 1, false).await.unwrap().1;
        assert!(
            !observed.required_checks_known,
            "a failing later rules page must not claim verified policy"
        );
        server.abort();
    }
    #[test]
    fn check_baselines_survive_provider_failure_without_turning_first_observation_into_a_trigger() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let mut unknown = snapshot(false, &[], &[]);
        unknown.required_checks_known = false;
        unknown.observable_required_checks.clear();
        apply(&mut s, &p.id, Ok(unknown.clone()));
        apply(&mut s, &p.id, Ok(snapshot(false, &[], &["build"])));
        assert!(s.data.artifact_data.attention.is_empty());
        apply(&mut s, &p.id, Ok(snapshot(false, &[], &[])));
        apply(&mut s, &p.id, Ok(unknown));
        apply(
            &mut s,
            &p.id,
            Ok(snapshot(false, &[], &["build", "build:slow"])),
        );
        assert_eq!(s.data.artifact_data.attention.len(), 2);
        apply(&mut s, &p.id, Ok(snapshot(false, &[], &["build"])));
        assert!(s
            .data
            .artifact_data
            .attention
            .iter()
            .find(|a| a.source_key.starts_with(
                &RequiredCheckIdentity {
                    context: "build:slow".into(),
                    app_id: None
                }
                .key()
            ))
            .is_some_and(|a| !a.active));
    }
    #[test]
    fn first_sync_baselines_acknowledgments_persist_and_new_occurrences_reopen_attention() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        apply(&mut s, &p.id, Ok(snapshot(true, &["10"], &["ci"])));
        assert_eq!(s.data.artifact_data.attention.len(), 1);
        let id = s.data.artifact_data.attention[0].id.clone();
        s.acknowledge_artifact(&id).unwrap();
        apply(&mut s, &p.id, Ok(snapshot(true, &["10"], &["ci"])));
        assert_eq!(s.data.artifact_data.attention.len(), 1);
        drop(s);
        let mut s = Store::open(&path).unwrap();
        assert!(s.data.artifact_data.attention[0].acknowledged_ms.is_some());
        apply(&mut s, &p.id, Ok(snapshot(false, &["10"], &[])));
        apply(&mut s, &p.id, Ok(snapshot(true, &["10", "11"], &["ci"])));
        assert_eq!(s.data.artifact_data.attention.len(), 4);
        assert_eq!(
            s.data
                .artifact_data
                .attention
                .iter()
                .filter(|a| a.active && a.acknowledged_ms.is_none())
                .count(),
            3
        );
        let before = s.data.artifact_data.artifacts[0].github.clone();
        apply(&mut s, &p.id, Err("HTTP 503".into()));
        assert_eq!(s.data.artifact_data.artifacts[0].github, before);
        assert!(s.data.artifact_data.artifacts[0]
            .access
            .contains("unverified"));
    }
    #[test]
    fn observations_share_reported_pr_and_do_not_reattach_detached_scopes_or_clear_handoffs() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        let a = s
            .report_artifact(
                &r.id,
                "handoff",
                ArtifactReference::Url {
                    url: "https://github.com/example/repo/pull/1".into(),
                },
                None,
                "PR",
                true,
            )
            .unwrap();
        apply(&mut s, &p.id, Ok(snapshot(false, &[], &[])));
        assert_eq!(s.data.artifact_data.artifacts.len(), 1);
        assert_eq!(s.data.artifact_data.artifacts[0].id, a.id);
        let attachment = s
            .data
            .artifact_data
            .attachments
            .iter()
            .find(|a| a.scope == AttachmentScope::Project(p.id.clone()))
            .unwrap()
            .id
            .clone();
        s.detach_artifact(&attachment, 1).unwrap();
        let mut closed = snapshot(false, &[], &[]);
        closed.state = "merged".into();
        apply(&mut s, &p.id, Ok(closed));
        assert!(
            !s.data
                .artifact_data
                .attachments
                .iter()
                .find(|a| a.id == attachment)
                .unwrap()
                .active
        );
        assert!(
            s.data
                .artifact_data
                .attention
                .iter()
                .find(|a| a.kind == "handoff")
                .unwrap()
                .active
        );
    }
    #[test]
    fn pending_checks_preserve_failure_until_definitive_recovery_then_can_fail_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let required = BTreeSet::from([RequiredCheckIdentity {
            context: "build".into(),
            app_id: Some(7),
        }]);
        let project = |checks: Vec<Value>| {
            let evaluation = evaluate_checks(&required, &checks, &[]);
            let mut view = snapshot(false, &[], &[]);
            view.observable_required_checks =
                required.difference(&evaluation.pending).cloned().collect();
            view.failing_required_checks = evaluation.failures;
            view.pending_required_checks = evaluation.pending;
            view
        };
        let run = |id, status: &str, conclusion: Option<&str>| serde_json::json!({"id":id,"name":"build","app":{"id":7},"status":status,"conclusion":conclusion});
        apply(
            &mut s,
            &p.id,
            Ok(project(vec![run(1, "completed", Some("success"))])),
        );
        apply(
            &mut s,
            &p.id,
            Ok(project(vec![run(2, "completed", Some("failure"))])),
        );
        let first = s.data.artifact_data.attention[0].id.clone();
        for (status, conclusion) in [
            ("queued", None),
            ("in_progress", None),
            ("completed", None),
            ("queued", Some("success")),
        ] {
            let mut checks = vec![run(3, status, conclusion)];
            checks.push(serde_json::json!({"id":999,"name":"build","app":{"id":8},"status":"completed","conclusion":"success"}));
            apply(&mut s, &p.id, Ok(project(checks)));
            assert_eq!(s.data.artifact_data.attention.len(), 1);
            assert!(s.data.artifact_data.attention[0].active);
            assert_eq!(s.data.artifact_data.attention[0].id, first);
        }
        apply(
            &mut s,
            &p.id,
            Ok(project(vec![run(4, "completed", Some("failure"))])),
        );
        assert_eq!(s.data.artifact_data.attention.len(), 1);
        apply(
            &mut s,
            &p.id,
            Ok(project(vec![run(5, "completed", Some("success"))])),
        );
        assert!(!s.data.artifact_data.attention[0].active);
        apply(
            &mut s,
            &p.id,
            Ok(project(vec![run(6, "completed", Some("failure"))])),
        );
        assert_eq!(s.data.artifact_data.attention.len(), 2);
        assert!(s.data.artifact_data.attention[1].active);
        let legacy = BTreeSet::from([RequiredCheckIdentity {
            context: "legacy".into(),
            app_id: None,
        }]);
        let evaluation = evaluate_checks(
            &legacy,
            &[],
            &[serde_json::json!({"id":1,"context":"legacy","state":"pending"})],
        );
        assert_eq!(evaluation.pending, legacy);
        assert!(evaluation.failures.is_empty());
    }
    #[test]
    fn replacing_or_removing_a_watch_retires_only_its_provider_attention() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let run = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        let observed = |s: &mut Store, view: PullObservation| {
            let watch = s.data.artifact_data.watches[0].clone();
            s.apply_github(SyncResult {
                cut_short: false,
                watches: vec![(watch.identity(), WatchCheck::healthy())],
                pulls: vec![PullUpdate {
                    repository: "example/repo".into(),
                    number: 1,
                    title: "PR".into(),
                    observation: Ok(view),
                    projects: vec![ProjectTarget {
                        project_id: p.id.clone(),
                        owner_login: watch.owner_login,
                        discovered: true,
                        watch_id: Some(watch.id),
                    }],
                }],
            })
            .unwrap();
        };
        observed(&mut s, snapshot(false, &[], &[]));
        observed(&mut s, snapshot(true, &["review-1"], &["build"]));
        s.report_artifact(
            &run.id,
            "handoff",
            ArtifactReference::Url {
                url: "https://github.com/example/repo/pull/1".into(),
            },
            None,
            "PR",
            true,
        )
        .unwrap();
        let acknowledged = s
            .data
            .artifact_data
            .attention
            .iter()
            .find(|a| a.kind == "changes_requested")
            .unwrap()
            .id
            .clone();
        s.acknowledge_artifact(&acknowledged).unwrap();
        let old_watch = s.data.artifact_data.watches[0].id.clone();
        let attachments = s.data.artifact_data.attachments.clone();
        let observation = s.data.artifact_data.artifacts[0].github.clone();
        s.watch_repository(&p.id, "example/repo", "owner", false)
            .unwrap();
        assert!(s
            .data
            .artifact_data
            .attention
            .iter()
            .filter(|a| a.kind != "handoff")
            .all(|a| !a.active));
        assert!(
            s.data
                .artifact_data
                .attention
                .iter()
                .find(|a| a.kind == "handoff")
                .unwrap()
                .active
        );
        assert!(s
            .data
            .artifact_data
            .attention
            .iter()
            .find(|a| a.id == acknowledged)
            .unwrap()
            .acknowledged_ms
            .is_some());
        assert_eq!(s.data.artifact_data.attachments, attachments);
        assert_eq!(s.data.artifact_data.artifacts[0].github, observation);
        s.watch_repository(&p.id, "example/repo", "owner", true)
            .unwrap();
        assert_ne!(s.data.artifact_data.watches[0].id, old_watch);
        observed(&mut s, snapshot(true, &["review-1"], &["build"]));
        assert!(s
            .data
            .artifact_data
            .attention
            .iter()
            .filter(|a| a.provider_watch_id.as_deref() == Some(old_watch.as_str()))
            .all(|a| !a.active));
        assert_eq!(
            s.data
                .artifact_data
                .attention
                .iter()
                .filter(|a| a.active && a.kind == "required_check")
                .count(),
            0
        );
        s.watch_repository(&p.id, "example/repo", "newowner", true)
            .unwrap();
        let mut next = snapshot(false, &[], &[]);
        next.requested_reviewers.insert("newowner".into());
        observed(&mut s, next);
        let new_watch = &s.data.artifact_data.watches[0].id;
        assert!(s
            .data
            .artifact_data
            .attention
            .iter()
            .filter(|a| a.active && a.kind != "handoff")
            .all(|a| a.provider_watch_id.as_ref() == Some(new_watch)));
    }
}
