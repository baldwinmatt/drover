//! Artifact identity, attachment history and owner attention, independent of providers.
use crate::state::{now_ms, StateData, Store};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use url::Url;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArtifactReference {
    Url {
        url: String,
    },
    File {
        host: String,
        path: String,
    },
    /// An execution host's observation. The hub never resolves this path locally.
    ExecutionFile {
        host: String,
        path: String,
        resolved_path: Option<String>,
        access: String,
    },
}
impl ArtifactReference {
    fn original_file(&self) -> Option<(&str, &str)> {
        match self {
            Self::File { host, path } | Self::ExecutionFile { host, path, .. } => {
                Some((host, path))
            }
            Self::Url { .. } => None,
        }
    }
    fn same_reference(&self, other: &Self) -> bool {
        self == other
            || self
                .original_file()
                .is_some_and(|file| Some(file) == other.original_file())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArtifactIdentity {
    UnresolvedFile { host: String, path: String },
    PullRequest { repository: String, number: u64 },
    Url { url: String },
    File { host: String, path: String },
}
impl ArtifactIdentity {
    pub fn link(&self) -> Option<String> {
        match self {
            Self::PullRequest { repository, number } => {
                Some(format!("https://github.com/{repository}/pull/{number}"))
            }
            Self::Url { url } => Some(url.clone()),
            Self::File { .. } | Self::UnresolvedFile { .. } => None,
        }
    }
    /// A public reference for the ledger: never query strings or credentials.
    pub fn ledger_reference(&self) -> String {
        match self {
            Self::File { host, path } | Self::UnresolvedFile { host, path } => {
                format!("{host}:{path}")
            }
            _ => {
                let mut url = Url::parse(&self.link().unwrap()).unwrap();
                url.set_query(None);
                url.set_fragment(None);
                url.to_string()
            }
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum AttachmentScope {
    Project(String),
    Workstream(String),
}
impl AttachmentScope {
    pub fn attribution(&self, data: &StateData) -> Result<(String, Option<String>)> {
        match self {
            Self::Project(id) => {
                anyhow::ensure!(data.projects.iter().any(|p| &p.id == id), "unknown project");
                Ok((id.clone(), None))
            }
            Self::Workstream(id) => {
                let w = data
                    .workstreams
                    .iter()
                    .find(|w| &w.id == id)
                    .context("unknown workstream")?;
                Ok((w.project_id.clone(), Some(id.clone())))
            }
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Artifact {
    #[serde(default)]
    pub references: BTreeSet<ArtifactReference>,
    #[serde(default)]
    pub aliases: BTreeSet<String>,
    pub id: String,
    pub identity: ArtifactIdentity,
    pub group: ArtifactGroup,
    #[serde(default)]
    pub classification: ArtifactClassification,
    pub title: String,
    pub access: String,
    pub source_runs: BTreeSet<String>,
    pub github: Option<crate::github::PullObservation>,
}
impl Artifact {
    /// A type observation can classify only the identity retained by this record.
    /// A changed alias does not fail attachment or confer verification on another file.
    fn observe_detection(&mut self, mut detection: ArtifactDetection) {
        if let ArtifactIdentity::File { host, path }
        | ArtifactIdentity::UnresolvedFile { host, path } = &self.identity
        {
            if host != &detection.host || (detection.verified && path != &detection.path) {
                detection.host = host.clone();
                detection.path = path.clone();
                detection.verified = false;
                detection.artifact_type = ArtifactType::Doc;
                detection.reason =
                    "Source identity changed during classification; type unverified".into();
            }
            self.classification.detected = Some(detection);
        }
    }
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactType {
    Doc,
    Map,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactClassification {
    pub declared: Option<ArtifactType>,
    pub detected: Option<ArtifactDetection>,
    pub owner_override: Option<ArtifactType>,
}
impl ArtifactClassification {
    pub fn effective(&self) -> ArtifactType {
        self.owner_override
            .or_else(|| {
                self.detected
                    .as_ref()
                    .filter(|d| d.verified)
                    .map(|d| d.artifact_type)
            })
            .unwrap_or(ArtifactType::Doc)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactDetection {
    pub artifact_type: ArtifactType,
    pub verified: bool,
    pub host: String,
    pub path: String,
    pub observed_ms: u64,
    pub reason: String,
}
/// Bounded, read-only execution-host observation. Failure is metadata, never an attachment error.
pub fn detect_file(host: &str, raw: &str) -> ArtifactDetection {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let read = || -> Result<(String, ArtifactType)> {
        let path = std::fs::canonicalize(absolute_path(raw)?).context("source unavailable")?;
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(&path)?;
        anyhow::ensure!(file.metadata()?.is_file(), "source is not a regular file");
        let mut text = String::new();
        Read::by_ref(&mut file)
            .take(65537)
            .read_to_string(&mut text)?;
        anyhow::ensure!(text.len() <= 65536, "source exceeds 64 KiB");
        let parts: Vec<_> = path.components().collect();
        let location = parts.len() >= 3
            && parts[parts.len() - 3].as_os_str() == ".scratch"
            && parts[parts.len() - 1].as_os_str() == "map.md"
            && path.parent().is_some_and(|p| p.join("issues").is_dir());
        let marked = text.lines().any(|l| l.trim() == "Label: wayfinder:map");
        Ok((
            path.to_string_lossy().into_owned(),
            if location || marked {
                ArtifactType::Map
            } else {
                ArtifactType::Doc
            },
        ))
    };
    match read() {
        Ok((path, artifact_type)) => ArtifactDetection {
            artifact_type,
            verified: true,
            host: host.into(),
            path,
            observed_ms: now_ms(),
            reason: "Verified source content and map location".into(),
        },
        Err(_) => ArtifactDetection {
            artifact_type: ArtifactType::Doc,
            verified: false,
            host: host.into(),
            path: raw.into(),
            observed_ms: now_ms(),
            reason: "Source could not be verified on its execution host".into(),
        },
    }
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactGroup {
    Pr,
    Doc,
    Link,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Attachment {
    pub id: String,
    pub artifact_id: String,
    pub scope: AttachmentScope,
    pub active: bool,
    pub revision: u64,
    pub changed_ms: u64,
    pub actor: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactReport {
    #[serde(default)]
    pub declared_type: Option<ArtifactType>,
    #[serde(default)]
    pub reference: Option<ArtifactReference>,
    #[serde(default)]
    pub identity: Option<ArtifactIdentity>,
    pub title: String,
    pub group: ArtifactGroup,
    pub id: String,
    pub run_id: String,
    pub artifact_id: String,
    pub handoff: bool,
    pub reported_ms: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactAttention {
    #[serde(default)]
    pub provider_watch_id: Option<String>,
    pub id: String,
    pub artifact_id: String,
    pub project_id: String,
    pub workstream_id: Option<String>,
    pub run_id: Option<String>,
    pub kind: String,
    pub source_key: String,
    pub created_ms: u64,
    pub active: bool,
    pub acknowledged_ms: Option<u64>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactData {
    pub artifacts: Vec<Artifact>,
    pub attachments: Vec<Attachment>,
    pub reports: Vec<ArtifactReport>,
    pub attention: Vec<ArtifactAttention>,
    pub watches: Vec<crate::github::RepositoryWatch>,
}

/// Associations are a view of current source identity, never durable artifact identity.
pub type ArtifactMapAssociations = BTreeMap<String, BTreeMap<String, String>>;
pub(crate) struct ArtifactMapContext {
    pub artifact_id: String,
    pub project_id: String,
    pub host: String,
    pub checkout: String,
    pub path: String,
}

fn clean(raw: &str, max: usize, label: &str) -> Result<String> {
    let s = raw.trim();
    anyhow::ensure!(
        !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control),
        "invalid {label}"
    );
    Ok(s.into())
}
pub fn repository(raw: &str) -> Result<String> {
    let name = raw
        .trim()
        .trim_end_matches('/')
        .strip_prefix("https://github.com/")
        .unwrap_or(raw.trim().trim_end_matches('/'))
        .trim_end_matches(".git");
    let parts: Vec<_> = name.split('/').collect();
    anyhow::ensure!(
        parts.len() == 2
            && parts[0].len() <= 39
            && parts[1].len() <= 100
            && parts.iter().all(|p| !p.is_empty()
                && *p != "."
                && *p != ".."
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))),
        "use a GitHub owner/repository URL or name"
    );
    Ok(name.to_ascii_lowercase())
}
fn absolute_path(raw: &str) -> Result<PathBuf> {
    let path = Path::new(raw);
    anyhow::ensure!(path.is_absolute(), "artifact file path must be absolute");
    Ok(path.to_path_buf())
}
/// Walk components in filesystem order. In particular, expand a symlink before
/// interpreting a following `..`; missing tails remain stable once created.
pub(crate) fn resolved_local_path(path: &Path) -> Result<PathBuf> {
    let mut pending: VecDeque<_> = path
        .components()
        .map(|c| c.as_os_str().to_os_string())
        .collect();
    let mut resolved = PathBuf::from("/");
    let mut links = 0;
    while let Some(part) = pending.pop_front() {
        if part == "/" {
            resolved = PathBuf::from("/");
            continue;
        }
        if part == "." {
            continue;
        }
        if part == ".." {
            resolved.pop();
            continue;
        }
        let candidate = resolved.join(&part);
        match std::fs::symlink_metadata(&candidate) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                links += 1;
                anyhow::ensure!(links <= 40, "artifact path contains a symlink loop");
                let target =
                    std::fs::read_link(&candidate).context("cannot resolve artifact symlink")?;
                for component in target.components().rev() {
                    pending.push_front(component.as_os_str().to_os_string());
                }
            }
            Ok(metadata) => {
                anyhow::ensure!(
                    pending.is_empty() || metadata.is_dir(),
                    "artifact path traverses a non-directory"
                );
                resolved.push(part);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => resolved.push(part),
            Err(e) => return Err(e).context("cannot resolve artifact path"),
        }
    }
    // realpath supplies the volume's canonical case and Unicode spelling.
    // Preserve missing tails so reporting a not-yet-created file is stable.
    let mut prefix = resolved;
    let mut tail = Vec::new();
    loop {
        match std::fs::canonicalize(&prefix) {
            Ok(mut canonical) => {
                canonical.extend(tail.into_iter().rev());
                return Ok(canonical);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tail.push(
                    prefix
                        .file_name()
                        .context("artifact has no existing path prefix")?
                        .to_os_string(),
                );
                prefix.pop();
            }
            Err(e) => return Err(e).context("cannot canonicalize artifact path"),
        }
    }
}
fn local_file_access(path: &Path) -> Result<&'static str> {
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::metadata(path) {
        Ok(metadata) => {
            anyhow::ensure!(metadata.is_file(), "artifact must be a regular file");
            // Do not follow a swapped symlink or wait for a FIFO writer after
            // the metadata check. Never read document contents for access status.
            match std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_NOCTTY)
                .open(path)
            {
                Ok(file) => {
                    anyhow::ensure!(
                        file.metadata()?.is_file(),
                        "artifact must be a regular file"
                    );
                    Ok("Available")
                }
                Err(_) => Ok("Unreadable"),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok("File missing"),
        Err(_) => Ok("Unreadable"),
    }
}
pub fn identify(
    reference: ArtifactReference,
    group: Option<ArtifactGroup>,
) -> Result<(ArtifactIdentity, ArtifactGroup, String)> {
    match reference {
        ArtifactReference::ExecutionFile {
            host,
            path,
            resolved_path,
            access,
        } => {
            anyhow::ensure!(
                group != Some(ArtifactGroup::Pr),
                "PR artifacts require a GitHub pull request URL"
            );
            let host = clean(&host, 200, "artifact host")?;
            let path = absolute_path(&clean(&path, 4000, "artifact path")?)?;
            let access = clean(&access, 200, "artifact access")?;
            let identity = match resolved_path {
                Some(resolved) => {
                    let resolved =
                        absolute_path(&clean(&resolved, 4000, "resolved artifact path")?)?;
                    anyhow::ensure!(
                        !resolved
                            .components()
                            .any(|c| matches!(c, std::path::Component::ParentDir)),
                        "execution-host artifact identity must already be resolved"
                    );
                    ArtifactIdentity::File {
                        host,
                        path: resolved.to_string_lossy().into(),
                    }
                }
                None => ArtifactIdentity::UnresolvedFile {
                    host,
                    path: path.to_string_lossy().into(),
                },
            };
            Ok((identity, group.unwrap_or(ArtifactGroup::Doc), access))
        }
        ArtifactReference::Url { url } => {
            let url =
                Url::parse(&clean(&url, 4000, "artifact URL")?).context("invalid artifact URL")?;
            anyhow::ensure!(
                matches!(url.scheme(), "http" | "https")
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none(),
                "use an HTTP(S) URL without embedded credentials"
            );
            if url.scheme() == "https"
                && matches!(url.host_str(), Some("github.com" | "www.github.com"))
                && url.port_or_known_default() == Some(443)
            {
                let p: Vec<_> = url.path().trim_matches('/').split('/').collect();
                if p.len() >= 4 && p[2] == "pull" {
                    let digits = |value: &str| {
                        !value.is_empty() && value.bytes().all(|c| c.is_ascii_digit())
                    };
                    let numbered = digits(p[3]);
                    let link = p[3] == "new"
                        || [".diff", ".patch"]
                            .iter()
                            .any(|suffix| p[3].strip_suffix(suffix).is_some_and(digits));
                    anyhow::ensure!(numbered || link, "invalid pull request number");
                    if numbered {
                        let number = p[3].parse::<u64>().context("invalid pull request number")?;
                        anyhow::ensure!(number > 0, "invalid pull request number");
                        let repository = repository(&format!("{}/{}", p[0], p[1]))?;
                        return Ok((
                            ArtifactIdentity::PullRequest { repository, number },
                            ArtifactGroup::Pr,
                            "Unverified".into(),
                        ));
                    }
                }
            }
            let group = group.unwrap_or(ArtifactGroup::Link);
            anyhow::ensure!(
                group != ArtifactGroup::Pr,
                "PR artifacts require a GitHub pull request URL"
            );
            Ok((
                ArtifactIdentity::Url {
                    url: url.to_string(),
                },
                group,
                "Unverified".into(),
            ))
        }
        ArtifactReference::File { host, path } => {
            anyhow::ensure!(
                group != Some(ArtifactGroup::Pr),
                "PR artifacts require a GitHub pull request URL"
            );
            let host = clean(&host, 200, "artifact host")?;
            let mut path = absolute_path(&clean(&path, 4000, "artifact path")?)?;
            let access = if host == "local" {
                path = match resolved_local_path(&path) {
                    Ok(path) => path,
                    Err(error)
                        if error
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied) =>
                    {
                        return Ok((
                            ArtifactIdentity::UnresolvedFile {
                                host,
                                path: path.to_string_lossy().into(),
                            },
                            group.unwrap_or(ArtifactGroup::Doc),
                            "Path inaccessible; identity unverified".into(),
                        ))
                    }
                    Err(error) => return Err(error),
                };
                local_file_access(&path)?
            } else {
                anyhow::ensure!(
                    !path
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir)),
                    "remote artifact path must already be resolved on its execution host"
                );
                "Host unverified"
            };
            Ok((
                ArtifactIdentity::File {
                    host,
                    path: path.to_string_lossy().into(),
                },
                group.unwrap_or(ArtifactGroup::Doc),
                access.into(),
            ))
        }
    }
}
/// Filesystem observations prepared before taking the Store lock. Applying an
/// artifact uses only these observations, including provisional alias recovery.
pub(crate) struct PreparedArtifact {
    declared_type: Option<ArtifactType>,
    detection: Option<ArtifactDetection>,
    reference: ArtifactReference,
    group: Option<ArtifactGroup>,
    resolutions: Vec<ArtifactResolution>,
}
struct ArtifactResolution {
    reference: ArtifactReference,
    group: Option<ArtifactGroup>,
    result: std::result::Result<(ArtifactIdentity, ArtifactGroup, String), String>,
}
impl PreparedArtifact {
    pub(crate) fn with_types(
        mut self,
        declared_type: Option<ArtifactType>,
        detection: Option<ArtifactDetection>,
    ) -> Self {
        self.declared_type = declared_type;
        if detection.is_some() {
            self.detection = detection;
        }
        self
    }

    pub(crate) fn read(
        data: &ArtifactData,
        reference: ArtifactReference,
        group: Option<ArtifactGroup>,
    ) -> Result<Self> {
        let primary = identify(reference.clone(), group)?;
        let host = match &primary.0 {
            ArtifactIdentity::File { host, .. } | ArtifactIdentity::UnresolvedFile { host, .. } => {
                Some(host)
            }
            _ => None,
        };
        let mut refs = Vec::new();
        for artifact in &data.artifacts {
            if matches!(&artifact.identity, ArtifactIdentity::UnresolvedFile {host:old,..} if Some(old)==host)
            {
                refs.extend(
                    artifact
                        .references
                        .iter()
                        .map(|r| (r.clone(), Some(artifact.group))),
                );
            }
        }
        for report in &data.reports {
            if matches!(&report.identity, Some(ArtifactIdentity::UnresolvedFile {host:old,..}) if Some(old)==host)
            {
                if let Some(reference) = &report.reference {
                    refs.push((reference.clone(), Some(report.group)));
                }
            }
        }
        let mut resolutions: Vec<_> = refs
            .into_iter()
            .map(|(r, g)| {
                let resolved = identify(r.clone(), g).map_err(|e| e.to_string());
                ArtifactResolution {
                    reference: r,
                    group: g,
                    result: resolved,
                }
            })
            .collect();
        resolutions.push(ArtifactResolution {
            reference: reference.clone(),
            group,
            result: Ok(primary),
        });
        let detection = match &reference {
            ArtifactReference::File { host, path } if host == "local" => {
                Some(detect_file(host, path))
            }
            _ => None,
        };
        let prepared = Self {
            declared_type: None,
            detection,
            reference,
            group,
            resolutions,
        };
        prepared.resolve(&prepared.reference, prepared.group)?;
        Ok(prepared)
    }
    fn resolve(
        &self,
        reference: &ArtifactReference,
        group: Option<ArtifactGroup>,
    ) -> Result<(ArtifactIdentity, ArtifactGroup, String)> {
        self.resolutions
            .iter()
            .find(|r| &r.reference == reference && r.group == group)
            .context("artifact references changed during preflight; retry")?
            .result
            .clone()
            .map_err(anyhow::Error::msg)
    }
}

/// Shared preflight for hub application and execution-host durable enqueue.
pub(crate) fn validate_report(
    report_id: &str,
    reference: &ArtifactReference,
    group: Option<ArtifactGroup>,
    title: &str,
    handoff: bool,
) -> Result<(String, String, ArtifactIdentity, ArtifactGroup)> {
    let report_id = clean(report_id, 200, "report ID")?;
    let title = if title.trim().is_empty() {
        String::new()
    } else {
        clean(title, 300, "artifact title")?
    };
    let (identity, group, _) = identify(reference.clone(), group)?;
    anyhow::ensure!(
        !handoff || matches!(identity, ArtifactIdentity::PullRequest { .. }),
        "handoff requires a PR artifact"
    );
    Ok((report_id, title, identity, group))
}
impl Store {
    pub(crate) fn artifact_map_contexts(&self) -> Vec<ArtifactMapContext> {
        let mut contexts = Vec::new();
        for artifact in &self.data.artifact_data.artifacts {
            if artifact.classification.effective() != ArtifactType::Map {
                continue;
            }
            let ArtifactIdentity::File { host, path } = &artifact.identity else {
                continue;
            };
            let mut projects = BTreeSet::new();
            for attachment in self
                .data
                .artifact_data
                .attachments
                .iter()
                .filter(|a| a.active && a.artifact_id == artifact.id)
            {
                if let Ok((project, _)) = attachment.scope.attribution(&self.data) {
                    projects.insert(project);
                }
            }
            for run in self
                .data
                .runs
                .iter()
                .filter(|r| artifact.source_runs.contains(&r.id))
            {
                if let Some(ws) = self
                    .data
                    .workstreams
                    .iter()
                    .find(|w| w.id == run.workstream_id)
                {
                    projects.insert(ws.project_id.clone());
                }
            }
            for project_id in projects {
                if let Some(checkout) = self
                    .data
                    .projects
                    .iter()
                    .find(|p| p.id == project_id)
                    .and_then(|p| p.checkouts.get(host))
                {
                    contexts.push(ArtifactMapContext {
                        artifact_id: artifact.id.clone(),
                        project_id,
                        host: host.clone(),
                        path: path.clone(),
                        checkout: checkout.clone(),
                    });
                }
            }
        }
        contexts
    }
    pub fn artifact_transaction<T>(
        &mut self,
        action: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let previous = self.data.artifact_data.clone();
        let previous_pushes = self.data.push_reports.clone();
        let result = action(self).and_then(|value| {
            let mut durable = self.data.artifact_data.clone();
            for next in &mut durable.watches {
                if let Some(old) = previous.watches.iter().find(|w| w.id == next.id) {
                    if next.last_sync_ms.is_some() && old.last_sync_ms.is_some() {
                        next.last_sync_ms = old.last_sync_ms;
                    }
                    if next.last_success_ms.is_some() && old.last_success_ms.is_some() {
                        next.last_success_ms = old.last_success_ms;
                    }
                }
            }
            if durable != previous || self.data.push_reports != previous_pushes {
                self.save()?;
            }
            Ok(value)
        });
        if result.is_err() {
            self.data.artifact_data = previous;
            self.data.push_reports = previous_pushes;
        }
        result
    }
    pub(crate) fn canonical_artifact_id(&self, id: &str) -> Option<String> {
        self.data
            .artifact_data
            .artifacts
            .iter()
            .find(|a| a.id == id || a.aliases.contains(id))
            .map(|a| a.id.clone())
    }
    fn merge_artifact_identity(&mut self, winner: &str, loser: &str) {
        let Some(index) = self
            .data
            .artifact_data
            .artifacts
            .iter()
            .position(|a| a.id == loser)
        else {
            return;
        };
        let removed = self.data.artifact_data.artifacts.remove(index);
        let target = self
            .data
            .artifact_data
            .artifacts
            .iter_mut()
            .find(|a| a.id == winner)
            .unwrap();
        if target.classification.owner_override.is_none() {
            target.classification.owner_override = removed.classification.owner_override;
        }
        if target.classification.declared.is_none() {
            target.classification.declared = removed.classification.declared;
        }
        if target.classification.detected.is_none() {
            if let Some(detection) = removed.classification.detected {
                target.observe_detection(detection);
            }
        }
        target.source_runs.extend(removed.source_runs);
        target.references.extend(removed.references);
        target.aliases.extend(removed.aliases);
        target.aliases.insert(removed.id);
        for attachment in &mut self.data.artifact_data.attachments {
            if attachment.artifact_id == loser {
                attachment.artifact_id = winner.into();
                attachment.revision += 1;
                attachment.actor = "drover".into();
                attachment.changed_ms = now_ms();
            }
        }
        for report in &mut self.data.artifact_data.reports {
            if report.artifact_id == loser {
                report.artifact_id = winner.into();
            }
        }
        for attention in &mut self.data.artifact_data.attention {
            if attention.artifact_id == loser {
                attention.artifact_id = winner.into();
            }
        }
        for push in &mut self.data.push_reports {
            if push.evidence_artifacts.remove(loser) {
                push.evidence_artifacts.insert(winner.into());
            }
        }
        let mut scopes: BTreeMap<AttachmentScope, usize> = BTreeMap::new();
        for index in 0..self.data.artifact_data.attachments.len() {
            if self.data.artifact_data.attachments[index].artifact_id != winner {
                continue;
            }
            let scope = self.data.artifact_data.attachments[index].scope.clone();
            if let Some(first) = scopes.get(&scope).copied() {
                let active = self.data.artifact_data.attachments[first].active
                    || self.data.artifact_data.attachments[index].active;
                for (position, new_active) in [(first, active), (index, false)] {
                    let attachment = &mut self.data.artifact_data.attachments[position];
                    if attachment.active != new_active {
                        attachment.active = new_active;
                        attachment.revision += 1;
                        attachment.actor = "drover".into();
                        attachment.changed_ms = now_ms();
                    }
                }
            } else {
                scopes.insert(scope, index);
            }
        }
    }
    pub(crate) fn ensure_artifact(
        &mut self,
        reference: ArtifactReference,
        group: Option<ArtifactGroup>,
        title: &str,
    ) -> Result<String> {
        let prepared = PreparedArtifact::read(&self.data.artifact_data, reference, group)?;
        self.ensure_prepared_artifact(&prepared, title)
    }
    fn ensure_prepared_artifact(
        &mut self,
        prepared: &PreparedArtifact,
        title: &str,
    ) -> Result<String> {
        let reference = prepared.reference.clone();
        let (identity, group, access) = prepared.resolve(&reference, prepared.group)?;
        let local_detection = prepared.detection.clone();
        let unresolved = matches!(identity, ArtifactIdentity::UnresolvedFile { .. });
        let mut candidates = vec![];
        for artifact in &self.data.artifact_data.artifacts {
            let same_reference = artifact
                .references
                .iter()
                .any(|old| old.same_reference(&reference))
                || matches!((&artifact.identity,&reference),(ArtifactIdentity::File {host:a,path:b},ArtifactReference::File {host:c,path:d}) if a==c && b==d);
            let provisional = matches!(artifact.identity, ArtifactIdentity::UnresolvedFile { .. });
            let resolves_to_identity = !unresolved
                && provisional
                && artifact.references.iter().any(|r| {
                    prepared
                        .resolve(r, Some(artifact.group))
                        .is_ok_and(|(resolved, _, _)| resolved == identity)
                });
            if artifact.identity == identity
                || (same_reference && (unresolved || provisional))
                || resolves_to_identity
            {
                candidates.push(artifact.id.clone());
            }
        }
        if let Some(id) = candidates.first().cloned() {
            for loser in candidates.iter().skip(1) {
                self.merge_artifact_identity(&id, loser);
            }
            let artifact = self
                .data
                .artifact_data
                .artifacts
                .iter_mut()
                .find(|a| a.id == id)
                .unwrap();
            let identity_changed = !unresolved && artifact.identity != identity;
            if !unresolved || matches!(artifact.identity, ArtifactIdentity::UnresolvedFile { .. }) {
                artifact.identity = identity.clone();
            }
            artifact.references.insert(reference);
            if matches!(
                identity,
                ArtifactIdentity::File { .. } | ArtifactIdentity::UnresolvedFile { .. }
            ) {
                artifact.access = access;
            }
            if identity_changed {
                for attachment in self
                    .data
                    .artifact_data
                    .attachments
                    .iter_mut()
                    .filter(|a| a.artifact_id == id)
                {
                    attachment.revision += 1;
                    attachment.actor = "drover".into();
                    attachment.changed_ms = now_ms();
                }
            }
            if !unresolved {
                for report in &mut self.data.artifact_data.reports {
                    if report.artifact_id == id
                        && report
                            .identity
                            .as_ref()
                            .is_some_and(|i| matches!(i, ArtifactIdentity::UnresolvedFile { .. }))
                    {
                        report.identity = Some(identity.clone());
                    }
                }
            }
            if let Some(detection) =
                local_detection.or_else(|| artifact.classification.detected.clone())
            {
                artifact.observe_detection(detection);
            }
            return Ok(id);
        }
        let title = if title.trim().is_empty() {
            identity.ledger_reference()
        } else {
            clean(title, 300, "artifact title")?
        };
        let id = format!("artifact_{}", crate::random_hex(6));
        let mut artifact = Artifact {
            id: id.clone(),
            identity,
            group,
            title,
            access,
            source_runs: BTreeSet::new(),
            github: None,
            classification: ArtifactClassification::default(),
            references: BTreeSet::from([reference]),
            aliases: BTreeSet::new(),
        };
        if let Some(detection) = local_detection {
            artifact.observe_detection(detection);
        }
        self.data.artifact_data.artifacts.push(artifact);
        Ok(id)
    }
    pub(crate) fn attach_record(
        &mut self,
        artifact_id: &str,
        scope: AttachmentScope,
        actor: &str,
    ) -> Result<()> {
        scope.attribution(&self.data)?;
        let artifact = self
            .data
            .artifact_data
            .artifacts
            .iter_mut()
            .find(|a| a.id == artifact_id)
            .context("unknown artifact")?;
        if let Some(detection) = artifact.classification.detected.clone() {
            artifact.observe_detection(detection);
        }
        if let Some(a) = self
            .data
            .artifact_data
            .attachments
            .iter_mut()
            .find(|a| a.artifact_id == artifact_id && a.scope == scope)
        {
            if !a.active {
                a.active = true;
                a.revision += 1;
                a.changed_ms = now_ms();
                a.actor = actor.into();
            }
        } else {
            self.data.artifact_data.attachments.push(Attachment {
                id: format!("attachment_{}", crate::random_hex(6)),
                artifact_id: artifact_id.into(),
                scope,
                active: true,
                revision: 1,
                changed_ms: now_ms(),
                actor: actor.into(),
            });
        }
        Ok(())
    }
    pub fn attach_artifact(
        &mut self,
        scope: AttachmentScope,
        reference: Option<ArtifactReference>,
        artifact_id: Option<String>,
        group: Option<ArtifactGroup>,
        title: &str,
    ) -> Result<Artifact> {
        let prepared = reference
            .map(|r| PreparedArtifact::read(&self.data.artifact_data, r, group))
            .transpose()?;
        self.attach_prepared_artifact(scope, artifact_id, title, prepared)
    }
    pub(crate) fn attach_prepared_artifact(
        &mut self,
        scope: AttachmentScope,
        artifact_id: Option<String>,
        title: &str,
        prepared: Option<PreparedArtifact>,
    ) -> Result<Artifact> {
        self.artifact_transaction(|s| {
            let id = match (prepared, artifact_id) {
                (Some(prepared), None) => s.ensure_prepared_artifact(&prepared, title)?,
                (None, Some(id)) => s.canonical_artifact_id(&id).context("unknown artifact")?,
                _ => bail!("provide one artifact reference or existing artifact ID"),
            };
            s.attach_record(&id, scope, "owner")?;
            Ok(s.data
                .artifact_data
                .artifacts
                .iter()
                .find(|a| a.id == id)
                .unwrap()
                .clone())
        })
    }
    pub fn set_artifact_type(
        &mut self,
        id: &str,
        owner_override: Option<ArtifactType>,
    ) -> Result<Artifact> {
        self.artifact_transaction(|s| {
            let id = s.canonical_artifact_id(id).context("unknown artifact")?;
            let a = s
                .data
                .artifact_data
                .artifacts
                .iter_mut()
                .find(|a| a.id == id)
                .unwrap();
            a.classification.owner_override = owner_override;
            Ok(a.clone())
        })
    }
    pub fn detach_artifact(&mut self, attachment_id: &str, expected_revision: u64) -> Result<()> {
        self.artifact_transaction(|s| {
            let a = s
                .data
                .artifact_data
                .attachments
                .iter_mut()
                .find(|a| a.id == attachment_id)
                .context("unknown attachment")?;
            anyhow::ensure!(
                a.revision == expected_revision
                    || (!a.active
                        && a.actor == "owner"
                        && expected_revision.checked_add(1) == Some(a.revision)),
                "attachment changed; refresh before detaching"
            );
            if a.active {
                a.active = false;
                a.revision += 1;
                a.changed_ms = now_ms();
                a.actor = "owner".into();
            }
            Ok(())
        })
    }
    pub fn report_artifact(
        &mut self,
        run_id: &str,
        report_id: &str,
        reference: ArtifactReference,
        group: Option<ArtifactGroup>,
        title: &str,
        handoff: bool,
    ) -> Result<Artifact> {
        let prepared = PreparedArtifact::read(&self.data.artifact_data, reference, group)?;
        self.report_prepared_artifact(run_id, report_id, title, handoff, prepared)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn report_typed_artifact(
        &mut self,
        run_id: &str,
        report_id: &str,
        reference: ArtifactReference,
        group: Option<ArtifactGroup>,
        title: &str,
        handoff: bool,
        declared_type: Option<ArtifactType>,
        detection: Option<ArtifactDetection>,
    ) -> Result<Artifact> {
        let prepared = PreparedArtifact::read(&self.data.artifact_data, reference, group)?
            .with_types(declared_type, detection);
        self.report_prepared_artifact(run_id, report_id, title, handoff, prepared)
    }
    pub(crate) fn report_prepared_artifact(
        &mut self,
        run_id: &str,
        report_id: &str,
        title: &str,
        handoff: bool,
        prepared: PreparedArtifact,
    ) -> Result<Artifact> {
        let declared_type = prepared.declared_type;
        let reference = prepared.reference.clone();
        let report_id = clean(report_id, 200, "report ID")?;
        let report_title = if title.trim().is_empty() {
            String::new()
        } else {
            clean(title, 300, "artifact title")?
        };
        let (report_identity, report_group, _) = prepared.resolve(&reference, prepared.group)?;
        anyhow::ensure!(
            !handoff || matches!(report_identity, ArtifactIdentity::PullRequest { .. }),
            "handoff requires a PR artifact"
        );
        self.artifact_transaction(|s| {
            let run = s
                .data
                .runs
                .iter()
                .find(|r| r.id == run_id)
                .context("unknown reporting run")?;
            anyhow::ensure!(
                run.status != crate::state::RunStatus::Failed,
                "run did not start"
            );
            if let ArtifactReference::ExecutionFile { host, .. } = &reference {
                anyhow::ensure!(
                    host == &run.host,
                    "execution-host artifact belongs to another host"
                );
            }
            let scope = AttachmentScope::Workstream(run.workstream_id.clone());
            let (project_id, workstream_id) = scope.attribution(&s.data)?;
            if let Some(report) = s
                .data
                .artifact_data
                .reports
                .iter()
                .find(|r| r.id == report_id && r.run_id == run_id)
                .cloned()
            {
                let artifact = s
                    .data
                    .artifact_data
                    .artifacts
                    .iter()
                    .find(|a| a.id == report.artifact_id)
                    .unwrap();
                let initial = report.identity.as_ref().unwrap_or(&artifact.identity);
                let expected_identity =
                    if matches!(initial, ArtifactIdentity::UnresolvedFile { .. })
                        && matches!(
                            report.reference.as_ref(),
                            Some(ArtifactReference::ExecutionFile { .. })
                        )
                        && report
                            .reference
                            .as_ref()
                            .is_some_and(|old| old.same_reference(&reference))
                    {
                        report_identity.clone()
                    } else if matches!(initial, ArtifactIdentity::UnresolvedFile { .. }) {
                        report
                            .reference
                            .as_ref()
                            .map(|original| {
                                prepared.resolve(original, Some(report.group)).map(|r| r.0)
                            })
                            .transpose()?
                            .unwrap_or_else(|| initial.clone())
                    } else {
                        initial.clone()
                    };
                anyhow::ensure!(
                    (expected_identity == report_identity
                        || (matches!(report_identity, ArtifactIdentity::UnresolvedFile { .. })
                            && report
                                .reference
                                .as_ref()
                                .is_some_and(|old| old.same_reference(&reference))))
                        && report.handoff == handoff
                        && report.title == report_title
                        && report.group == report_group
                        && report.declared_type == declared_type,
                    "report ID already belongs to another report"
                );
                // An exact retry refreshes identity-bound source evidence through preflight,
                // but must not replay an older declaration over a newer report.
                let id = s.ensure_prepared_artifact(&prepared, title)?;
                anyhow::ensure!(
                    s.canonical_artifact_id(&report.artifact_id).as_deref() == Some(id.as_str()),
                    "report reference changed identity"
                );
                return Ok(s
                    .data
                    .artifact_data
                    .artifacts
                    .iter()
                    .find(|a| a.id == id)
                    .unwrap()
                    .clone());
            }
            let id = s.ensure_prepared_artifact(&prepared, title)?;
            let artifact = s
                .data
                .artifact_data
                .artifacts
                .iter_mut()
                .find(|a| a.id == id)
                .unwrap();
            anyhow::ensure!(
                !handoff || matches!(artifact.identity, ArtifactIdentity::PullRequest { .. }),
                "handoff requires a PR artifact"
            );
            if declared_type.is_some() {
                artifact.classification.declared = declared_type;
            }
            artifact.source_runs.insert(run_id.into());
            let artifact = artifact.clone();
            s.attach_record(&id, scope, &format!("run:{run_id}"))?;
            s.data.artifact_data.reports.push(ArtifactReport {
                declared_type,
                reference: Some(reference),
                identity: Some(artifact.identity.clone()),
                title: report_title,
                group: report_group,
                id: report_id.clone(),
                run_id: run_id.into(),
                artifact_id: id.clone(),
                handoff,
                reported_ms: now_ms(),
            });
            if handoff {
                s.attend(
                    &id,
                    &project_id,
                    workstream_id,
                    Some(run_id.into()),
                    "handoff",
                    &format!("{run_id}:{report_id}"),
                );
            }
            Ok(artifact)
        })
    }
    pub(crate) fn attend(
        &mut self,
        artifact_id: &str,
        project_id: &str,
        workstream_id: Option<String>,
        run_id: Option<String>,
        kind: &str,
        source_key: &str,
    ) {
        let provider_watch_id = if kind == "handoff" {
            None
        } else {
            self.data
                .artifact_data
                .artifacts
                .iter()
                .find(|a| a.id == artifact_id)
                .and_then(|artifact| match &artifact.identity {
                    ArtifactIdentity::PullRequest { repository, .. } => self
                        .data
                        .artifact_data
                        .watches
                        .iter()
                        .find(|w| w.project_id == project_id && &w.repository == repository)
                        .map(|w| w.id.clone()),
                    _ => None,
                })
        };
        if self.data.artifact_data.attention.iter().any(|a| {
            a.artifact_id == artifact_id
                && a.source_key == source_key
                && a.kind == kind
                && a.project_id == project_id
                && a.provider_watch_id == provider_watch_id
        }) {
            return;
        }
        self.data.artifact_data.attention.push(ArtifactAttention {
            provider_watch_id,
            id: format!("attention_{}", crate::random_hex(6)),
            artifact_id: artifact_id.into(),
            project_id: project_id.into(),
            workstream_id,
            run_id,
            kind: kind.into(),
            source_key: source_key.into(),
            created_ms: now_ms(),
            active: true,
            acknowledged_ms: None,
        });
    }
    pub fn acknowledge_artifact(&mut self, id: &str) -> Result<()> {
        self.artifact_transaction(|s| {
            let item = s
                .data
                .artifact_data
                .attention
                .iter_mut()
                .find(|a| a.id == id)
                .context("unknown attention item")?;
            if item.acknowledged_ms.is_none() {
                item.acknowledged_ms = Some(now_ms());
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn github_pull_new_urls_are_links_at_any_depth() {
        for url in [
            "https://github.com/o/r/pull/new",
            "https://github.com/o/r/pull/new/",
            "https://github.com/o/r/pull/new/branch",
        ] {
            let (identity, group, _) = identify(ArtifactReference::Url { url: url.into() }, None)
                .unwrap_or_else(|e| panic!("{url}: {e}"));
            assert_eq!(group, ArtifactGroup::Link, "{url}");
            assert!(matches!(identity, ArtifactIdentity::Url { .. }), "{url}");
        }
    }
    fn setup() -> (tempfile::TempDir, Store, String, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        (dir, s, p.id, w.id, r.id)
    }
    fn pr() -> ArtifactReference {
        ArtifactReference::Url {
            url: "https://github.com/Example/Repo/pull/12/files?ignored=true#discussion".into(),
        }
    }
    #[test]
    fn automatic_attachment_retirement_is_not_an_owner_detach_retry() {
        let (_dir, mut store, _, workstream, _) = setup();
        store
            .attach_artifact(
                AttachmentScope::Workstream(workstream),
                Some(pr()),
                None,
                None,
                "PR",
            )
            .unwrap();
        let attachment = &mut store.data.artifact_data.attachments[0];
        attachment.active = false;
        attachment.actor = "drover".into();
        attachment.revision += 1;
        let id = attachment.id.clone();
        assert!(
            store.detach_artifact(&id, 1).is_err(),
            "automatic duplicate retirement falsely acknowledged an owner detach"
        );
    }

    #[test]
    fn github_creation_and_diff_links_are_not_pull_request_identities() {
        for path in ["new/feature", "12.diff", "12.patch"] {
            let (identity, group, _) = identify(
                ArtifactReference::Url {
                    url: format!("https://github.com/o/r/pull/{path}"),
                },
                Some(ArtifactGroup::Link),
            )
            .unwrap();
            assert!(matches!(identity, ArtifactIdentity::Url { .. }));
            assert_eq!(group, ArtifactGroup::Link);
        }
        for url in [
            "http://github.com:8080/o/r/pull/1",
            "http://github.com/o/r/pull/1",
        ] {
            assert!(matches!(
                identify(ArtifactReference::Url { url: url.into() }, None)
                    .unwrap()
                    .0,
                ArtifactIdentity::Url { .. }
            ));
        }
        for suffix in ["nope", "0", "+5"] {
            assert!(identify(
                ArtifactReference::Url {
                    url: format!("https://github.com/o/r/pull/{suffix}")
                },
                None
            )
            .is_err());
        }
    }

    #[test]
    fn verified_types_override_declarations_and_owner_corrections_survive_reports_and_restart() {
        let (dir, mut s, _, _, run) = setup();
        let path = dir.path().join("marked.md");
        std::fs::write(&path, "# Map\nLabel: wayfinder:map\n").unwrap();
        let reference = ArtifactReference::File {
            host: "local".into(),
            path: path.to_string_lossy().into(),
        };
        let map = s
            .report_typed_artifact(
                &run,
                "map",
                reference.clone(),
                None,
                "Map",
                false,
                Some(ArtifactType::Doc),
                None,
            )
            .unwrap();
        assert_eq!(map.classification.declared, Some(ArtifactType::Doc));
        assert_eq!(map.classification.effective(), ArtifactType::Map);
        s.set_artifact_type(&map.id, Some(ArtifactType::Doc))
            .unwrap();
        let again = s
            .report_typed_artifact(
                &run,
                "map2",
                reference.clone(),
                None,
                "Map",
                false,
                Some(ArtifactType::Map),
                None,
            )
            .unwrap();
        assert_eq!(again.id, map.id);
        assert_eq!(again.classification.effective(), ArtifactType::Doc);
        let replay = s
            .report_typed_artifact(
                &run,
                "map",
                reference.clone(),
                None,
                "Map",
                false,
                Some(ArtifactType::Doc),
                None,
            )
            .unwrap();
        assert_eq!(
            replay.classification.declared,
            Some(ArtifactType::Map),
            "replaying an older report must not undo a newer declaration"
        );
        assert_eq!(
            replay.classification.owner_override,
            Some(ArtifactType::Doc)
        );

        assert_eq!(s.data.artifact_data.artifacts.len(), 1);
        assert_eq!(s.data.artifact_data.attachments.len(), 1);
        assert!(s.data.planning.maps.is_empty());
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        assert_eq!(
            s.data.artifact_data.artifacts[0]
                .classification
                .owner_override,
            Some(ArtifactType::Doc)
        );
        let automatic = s.set_artifact_type(&map.id, None).unwrap();
        assert_eq!(automatic.classification.effective(), ArtifactType::Map);
        assert!(s
            .report_typed_artifact(
                &run,
                "map",
                reference,
                None,
                "Map",
                false,
                Some(ArtifactType::Map),
                None
            )
            .is_err());
    }
    #[test]
    fn ancestor_named_map_does_not_classify_a_descendant_document_as_a_map() {
        let (dir, mut s, _, _, run) = setup();
        let notes = dir.path().join(".scratch/effort/map.md/notes");
        std::fs::create_dir_all(notes.join("issues")).unwrap();
        let file = notes.join("spec.md");
        std::fs::write(&file, "# A specification, not a map\n").unwrap();
        let artifact = s
            .report_typed_artifact(
                &run,
                "descendant",
                ArtifactReference::File {
                    host: "local".into(),
                    path: file.to_string_lossy().into(),
                },
                None,
                "Spec",
                false,
                Some(ArtifactType::Doc),
                None,
            )
            .unwrap();
        assert!(artifact.classification.detected.as_ref().unwrap().verified);
        assert_eq!(artifact.classification.effective(), ArtifactType::Doc);
        std::fs::write(&file, "# Explicit map\nLabel: wayfinder:map\n").unwrap();
        assert_eq!(
            detect_file("local", file.to_str().unwrap()).artifact_type,
            ArtifactType::Map,
            "an explicit marker remains independent of location"
        );
    }
    #[test]
    fn source_detection_is_bounded_and_never_reads_another_hosts_file() {
        let (dir, mut s, _, _, run) = setup();
        let folder = dir.path().join(".scratch/effort");
        std::fs::create_dir_all(folder.join("issues")).unwrap();
        let path = folder.join("map.md");
        std::fs::write(&path, "# A map\n").unwrap();
        assert_eq!(
            detect_file("local", path.to_str().unwrap()).artifact_type,
            ArtifactType::Map
        );
        let remote = s
            .report_typed_artifact(
                &run,
                "remote",
                ArtifactReference::File {
                    host: "linux".into(),
                    path: path.to_string_lossy().into(),
                },
                None,
                "Remote",
                false,
                Some(ArtifactType::Map),
                None,
            )
            .unwrap();
        assert_eq!(remote.classification.effective(), ArtifactType::Doc);
        assert!(remote.classification.detected.is_none());
        let missing = dir.path().join("missing.md");
        let unverified = s
            .report_typed_artifact(
                &run,
                "missing",
                ArtifactReference::File {
                    host: "local".into(),
                    path: missing.to_string_lossy().into(),
                },
                None,
                "Missing",
                false,
                Some(ArtifactType::Map),
                None,
            )
            .unwrap();
        assert!(!unverified.classification.detected.unwrap().verified);
        assert_eq!(s.data.artifact_data.attachments.len(), 2);
        let fifo = dir.path().join("fifo.md");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(!detect_file("local", fifo.to_str().unwrap()).verified);
        std::fs::write(&path, vec![b'a'; 65537]).unwrap();
        assert!(!detect_file("local", path.to_str().unwrap()).verified);
    }
    #[test]
    fn a_changed_detection_identity_does_not_block_a_remote_attachment() {
        let (_dir, mut s, _, _, run) = setup();
        s.data.runs.iter_mut().find(|r| r.id == run).unwrap().host = "linux".into();
        let a = s
            .report_typed_artifact(
                &run,
                "changed",
                ArtifactReference::ExecutionFile {
                    host: "linux".into(),
                    path: "/checkout/alias.md".into(),
                    resolved_path: Some("/checkout/new.md".into()),
                    access: "Available".into(),
                },
                None,
                "Changed",
                false,
                Some(ArtifactType::Map),
                Some(ArtifactDetection {
                    artifact_type: ArtifactType::Map,
                    verified: true,
                    host: "linux".into(),
                    path: "/checkout/old.md".into(),
                    observed_ms: now_ms(),
                    reason: "Verified".into(),
                }),
            )
            .unwrap();
        assert_eq!(a.classification.effective(), ArtifactType::Doc);
        assert!(!a.classification.detected.unwrap().verified);
        assert_eq!(s.data.artifact_data.attachments.len(), 1);
    }
    #[test]
    fn type_edit_failure_restores_memory_and_shared_attachments() {
        let (dir, mut s, p, _, run) = setup();
        let path = dir.path().join("map.md");
        std::fs::write(&path, "Label: wayfinder:map\n").unwrap();
        let a = s
            .report_artifact(
                &run,
                "a",
                ArtifactReference::File {
                    host: "local".into(),
                    path: path.to_string_lossy().into(),
                },
                None,
                "Map",
                false,
            )
            .unwrap();
        s.attach_artifact(
            AttachmentScope::Project(p),
            None,
            Some(a.id.clone()),
            None,
            "",
        )
        .unwrap();
        let before = s.data.artifact_data.clone();
        std::fs::remove_file(dir.path().join("state.json")).unwrap();
        std::fs::create_dir(dir.path().join("state.json")).unwrap();
        assert!(s.set_artifact_type(&a.id, Some(ArtifactType::Doc)).is_err());
        assert_eq!(s.data.artifact_data, before);
    }
    #[test]
    fn identities_share_prs_and_resolve_local_file_aliases_without_merging_hosts() {
        let (a, _, _) = identify(pr(), None).unwrap();
        let (b, _, _) = identify(
            ArtifactReference::Url {
                url: "https://github.com/example/repo/pull/12".into(),
            },
            None,
        )
        .unwrap();
        assert_eq!(a, b);
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("doc.md"), "fixture").unwrap();
        std::os::unix::fs::symlink(dir.path().join("doc.md"), dir.path().join("alias")).unwrap();
        let file = |host: &str, name: &str| {
            identify(
                ArtifactReference::File {
                    host: host.into(),
                    path: dir.path().join(name).to_string_lossy().into(),
                },
                None,
            )
            .unwrap()
            .0
        };
        assert_eq!(file("local", "doc.md"), file("local", "alias"));
        assert_ne!(file("local", "doc.md"), file("remote", "doc.md"));
        assert!(identify(
            ArtifactReference::Url {
                url: "https://secret:token@example.test/".into()
            },
            None
        )
        .is_err());
    }
    #[test]
    fn case_and_unicode_aliases_share_existing_prefix_identity() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = dir.path().join("Café");
        std::fs::create_dir(&canonical).unwrap();
        std::fs::write(canonical.join("Plan.md"), "fixture").unwrap();
        let aliases = [
            dir.path().join("café/plan.md"),
            dir.path().join("Cafe\u{301}/Plan.md"),
        ];
        for alias in aliases {
            if !alias.exists() {
                eprintln!("filesystem does not equate alias {}", alias.display());
                continue;
            }
            let identify_file = |path: &Path| {
                identify(
                    ArtifactReference::File {
                        host: "local".into(),
                        path: path.to_str().unwrap().into(),
                    },
                    None,
                )
                .unwrap()
                .0
            };
            assert_eq!(
                identify_file(&canonical.join("Plan.md")),
                identify_file(&alias)
            );
            // A missing tail still inherits the canonical spelling of its existing directory.
            assert_eq!(
                identify_file(&canonical.join("missing.md")),
                identify_file(&alias.parent().unwrap().join("missing.md"))
            );
        }
    }

    #[test]
    fn repository_names_are_bounded_before_they_can_enter_state_or_ledger() {
        assert!(repository(&format!("{}/{}", "a".repeat(39), "b".repeat(100))).is_ok());
        assert!(repository(&format!("{}/b", "a".repeat(40))).is_err());
        assert!(repository(&format!("a/{}", "b".repeat(101))).is_err());
        assert!(identify(
            ArtifactReference::Url {
                url: format!("https://github.com/a/{}/pull/1", "b".repeat(101))
            },
            None
        )
        .is_err());
    }

    #[test]
    fn a_missing_local_file_keeps_its_resolved_identity_when_it_appears() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("real")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("alias")).unwrap();
        let reference = ArtifactReference::File {
            host: "local".into(),
            path: dir.path().join("alias/missing.md").to_string_lossy().into(),
        };
        let before = identify(reference.clone(), None).unwrap();
        assert_eq!(before.2, "File missing");
        std::fs::write(dir.path().join("real/missing.md"), "synthetic document").unwrap();
        let after = identify(reference, None).unwrap();
        assert_eq!(before.0, after.0);
        assert_eq!(after.2, "Available");
    }
    #[test]
    fn symlinks_resolve_before_parent_components_for_existing_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let other = dir.path().join("other");
        std::fs::create_dir(&work).unwrap();
        std::fs::create_dir_all(other.join("child")).unwrap();
        std::os::unix::fs::symlink(other.join("child"), work.join("link")).unwrap();
        std::fs::write(other.join("doc.md"), "correct target").unwrap();
        std::fs::write(work.join("doc.md"), "different target").unwrap();
        let reference = |path: PathBuf| ArtifactReference::File {
            host: "local".into(),
            path: path.to_string_lossy().into(),
        };
        assert_eq!(
            identify(reference(work.join("link/../doc.md")), None)
                .unwrap()
                .0,
            identify(reference(other.join("doc.md")), None).unwrap().0
        );
        let missing = reference(work.join("link/../missing/new.md"));
        let before = identify(missing.clone(), None).unwrap();
        std::fs::create_dir(other.join("missing")).unwrap();
        std::fs::write(other.join("missing/new.md"), "new target").unwrap();
        assert_eq!(before.0, identify(missing, None).unwrap().0);
    }
    #[test]
    fn stale_detach_retries_cannot_remove_a_newer_report_attachment() {
        let (_dir, mut s, _, _, r) = setup();
        let artifact = s
            .report_artifact(&r, "first", pr(), None, "PR", false)
            .unwrap();
        let a = s
            .data
            .artifact_data
            .attachments
            .iter()
            .find(|a| a.artifact_id == artifact.id)
            .unwrap()
            .clone();
        s.detach_artifact(&a.id, a.revision).unwrap();
        let count = s.ledger_events().unwrap().len();
        s.detach_artifact(&a.id, a.revision).unwrap();
        assert_eq!(s.ledger_events().unwrap().len(), count);
        s.report_artifact(&r, "new-report", pr(), None, "PR", false)
            .unwrap();
        let count = s.ledger_events().unwrap().len();
        assert!(s.detach_artifact(&a.id, a.revision).is_err());
        assert!(
            s.data
                .artifact_data
                .attachments
                .iter()
                .find(|current| current.id == a.id)
                .unwrap()
                .active
        );
        assert_eq!(s.ledger_events().unwrap().len(), count);
    }
    #[test]
    fn reports_reattach_only_for_new_ids_and_detach_keeps_other_scopes_and_provenance() {
        let (_dir, mut s, p, w, r) = setup();
        let a = s
            .report_artifact(&r, "first", pr(), None, "PR", true)
            .unwrap();
        s.attach_artifact(
            AttachmentScope::Project(p),
            None,
            Some(a.id.clone()),
            None,
            "",
        )
        .unwrap();
        let attachment = s
            .data
            .artifact_data
            .attachments
            .iter()
            .find(|a| a.scope == AttachmentScope::Workstream(w.clone()))
            .unwrap()
            .id
            .clone();
        s.detach_artifact(&attachment, 1).unwrap();
        s.report_artifact(&r, "first", pr(), None, "PR", true)
            .unwrap();
        assert!(
            !s.data
                .artifact_data
                .attachments
                .iter()
                .find(|a| a.id == attachment)
                .unwrap()
                .active
        );
        assert_eq!(s.data.artifact_data.attention.len(), 1);
        s.report_artifact(&r, "second", pr(), None, "PR", true)
            .unwrap();
        assert!(s.data.artifact_data.attachments.iter().all(|a| a.active));
        assert_eq!(s.data.artifact_data.artifacts.len(), 1);
        assert_eq!(s.data.artifact_data.attention.len(), 2);
        assert!(s
            .report_artifact(
                &r,
                "first",
                ArtifactReference::Url {
                    url: "https://example.test/other".into()
                },
                None,
                "",
                false
            )
            .is_err());
        assert_eq!(s.data.artifact_data.reports.len(), 2);
        assert!(s
            .report_artifact(&r, "first", pr(), None, "Changed title", true)
            .is_err());
    }
    #[test]
    fn failed_artifact_save_rolls_back_and_does_not_poison_a_later_commit() {
        let (dir, mut s, _, w, _) = setup();
        let tmp = dir.path().join("state.json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        assert!(s
            .attach_artifact(AttachmentScope::Workstream(w), Some(pr()), None, None, "")
            .is_err());
        assert!(s.data.artifact_data.artifacts.is_empty());
        assert!(
            s.data
                .ledger_outbox
                .iter()
                .all(|e| !e.kind.starts_with("artifact_")),
            "failed attachment left phantom outbox events"
        );
        std::fs::remove_dir(tmp).unwrap();
        s.create_project("Later").unwrap();
        let s = Store::open(dir.path().join("state.json")).unwrap();
        assert!(s.data.artifact_data.artifacts.is_empty());
        assert!(
            s.ledger_events()
                .unwrap()
                .iter()
                .all(|e| !e.kind.starts_with("artifact_")),
            "failed attachment leaked into durable history"
        );
    }
    struct RestoreSearch {
        path: PathBuf,
    }
    impl Drop for RestoreSearch {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o700)).ok();
        }
    }
    #[test]
    fn execution_file_observations_reconcile_without_resolving_on_the_hub() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let run = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        s.data.runs[0].host = "linux".into();
        let reference = |resolved: Option<&str>| ArtifactReference::ExecutionFile {
            host: "linux".into(),
            path: "/unsearchable/link/../doc.md".into(),
            resolved_path: resolved.map(str::to_string),
            access: if resolved.is_some() {
                "Readable"
            } else {
                "Path inaccessible; identity unverified"
            }
            .into(),
        };
        let a = s
            .report_artifact(&run.id, "r1", reference(None), None, "Doc", false)
            .unwrap();
        assert!(matches!(
            a.identity,
            ArtifactIdentity::UnresolvedFile { .. }
        ));
        let attachment = s.data.artifact_data.attachments[0].clone();
        s.detach_artifact(&attachment.id, attachment.revision)
            .unwrap();
        let b = s
            .report_artifact(
                &run.id,
                "r1",
                reference(Some("/actual/doc.md")),
                None,
                "Doc",
                false,
            )
            .unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(
            b.identity,
            ArtifactIdentity::File {
                host: "linux".into(),
                path: "/actual/doc.md".into()
            }
        );
        assert!(!s.data.artifact_data.attachments[0].active);
        assert_eq!(s.data.artifact_data.reports.len(), 1);
        let inaccessible_again = s
            .report_artifact(&run.id, "r1", reference(None), None, "Doc", false)
            .unwrap();
        assert_eq!(inaccessible_again.identity, b.identity);
        assert!(!s.data.artifact_data.attachments[0].active);
        let mut foreign = reference(Some("/actual/doc.md"));
        if let ArtifactReference::ExecutionFile { host, .. } = &mut foreign {
            *host = "another-host".into();
        }
        assert!(s
            .report_artifact(&run.id, "bad-host", foreign, None, "Doc", false)
            .is_err());
        assert_eq!(s.data.artifact_data.artifacts.len(), 1);
    }

    #[test]
    fn inaccessible_reports_reconcile_aliases_without_duplicate_active_attachments() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("permission-denied regression requires an unprivileged test user");
            return;
        }
        let (dir, mut s, p, w, r) = setup();
        let private = dir.path().join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::write(private.join("doc.md"), "synthetic document").unwrap();
        std::os::unix::fs::symlink("doc.md", private.join("alias.md")).unwrap();
        let _restore = RestoreSearch {
            path: private.clone(),
        };
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o0)).unwrap();
        let reference = |name: &str| ArtifactReference::File {
            host: "local".into(),
            path: private.join(name).to_string_lossy().into(),
        };
        let first = s
            .report_artifact(&r, "blocked-first", reference("doc.md"), None, "Doc", false)
            .unwrap();
        let second = s
            .report_artifact(
                &r,
                "blocked-alias",
                reference("alias.md"),
                None,
                "Alias",
                false,
            )
            .unwrap();
        assert_ne!(first.id, second.id);
        assert!(matches!(
            first.identity,
            ArtifactIdentity::UnresolvedFile { .. }
        ));
        assert!(first.access.contains("identity unverified"));
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        let resolved = s
            .report_artifact(&r, "recovered", reference("doc.md"), None, "Doc", false)
            .unwrap();
        assert_eq!(resolved.id, first.id);
        assert!(matches!(resolved.identity, ArtifactIdentity::File { .. }));
        assert_eq!(resolved.access, "Available");
        assert!(resolved.aliases.contains(&second.id));
        assert_eq!(s.data.artifact_data.artifacts.len(), 1);
        assert_eq!(
            s.data
                .artifact_data
                .attachments
                .iter()
                .filter(|a| a.active && a.scope == AttachmentScope::Workstream(w.clone()))
                .count(),
            1
        );
        s.report_artifact(
            &r,
            "blocked-alias",
            reference("alias.md"),
            None,
            "Alias",
            false,
        )
        .unwrap();
        assert!(s
            .data
            .artifact_data
            .reports
            .iter()
            .all(|report| report.artifact_id == first.id));
        s.attach_artifact(AttachmentScope::Project(p), None, Some(second.id), None, "")
            .unwrap();
        let active = s
            .data
            .artifact_data
            .attachments
            .iter()
            .find(|a| a.active && a.scope == AttachmentScope::Workstream(w.clone()))
            .unwrap()
            .clone();
        s.detach_artifact(&active.id, active.revision).unwrap();
        s.report_artifact(&r, "blocked-first", reference("doc.md"), None, "Doc", false)
            .unwrap();
        assert!(
            !s.data
                .artifact_data
                .attachments
                .iter()
                .find(|a| a.id == active.id)
                .unwrap()
                .active
        );
        let path = dir.path().join("state.json");
        drop(s);
        let s = Store::open(path).unwrap();
        assert_eq!(s.data.artifact_data.artifacts.len(), 1);
        assert!(s
            .ledger_events()
            .unwrap()
            .iter()
            .any(|e| e.kind == "artifact_identity_reconciled"));
    }
    #[test]
    fn recovered_detached_provisional_report_stays_detached_on_replay() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("permission-denied regression requires an unprivileged test user");
            return;
        }
        let (dir, mut s, _, _, r) = setup();
        let private = dir.path().join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::write(private.join("doc.md"), "synthetic document").unwrap();
        let _restore = RestoreSearch {
            path: private.clone(),
        };
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o0)).unwrap();
        let reference = ArtifactReference::File {
            host: "local".into(),
            path: private.join("doc.md").to_string_lossy().into(),
        };
        let original = s
            .report_artifact(&r, "original", reference.clone(), None, "Doc", false)
            .unwrap();
        let attachment = s.data.artifact_data.attachments[0].clone();
        s.detach_artifact(&attachment.id, attachment.revision)
            .unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        let recovered = s
            .report_artifact(&r, "original", reference.clone(), None, "Doc", false)
            .unwrap();
        assert_eq!(original.id, recovered.id);
        assert!(!s.data.artifact_data.attachments[0].active);
        s.report_artifact(&r, "new-report", reference, None, "Doc", false)
            .unwrap();
        assert_eq!(s.data.artifact_data.artifacts.len(), 1);
        assert!(s.data.artifact_data.attachments[0].active);
    }
}
