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
impl ArtifactReport {
    /// Whether a report with these fields is an exact retry of this one. It
    /// compares the reference as sent, not the identity it resolves to, which
    /// needs a filesystem read.
    pub(crate) fn repeats(
        &self,
        report_id: &str,
        reference: &ArtifactReference,
        group: Option<ArtifactGroup>,
        title: &str,
        handoff: bool,
        declared_type: Option<ArtifactType>,
    ) -> bool {
        if self.id != report_id.trim() {
            return false;
        }
        validate_report(report_id, reference, group, title, handoff).is_ok_and(
            |(_, title, _, group)| {
                self.reference
                    .as_ref()
                    .is_some_and(|own| own.same_reference(reference))
                    && self.title == title
                    && self.group == group
                    && self.handoff == handoff
                    && self.declared_type == declared_type
            },
        )
    }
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
    /// The latest GitHub read could not confirm this item.
    #[serde(default)]
    pub stale: bool,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactData {
    pub artifacts: Vec<Artifact>,
    pub attachments: Vec<Attachment>,
    pub reports: Vec<ArtifactReport>,
    pub attention: Vec<ArtifactAttention>,
    pub watches: Vec<crate::github::RepositoryWatch>,
    /// Drover-owned Markview sessions on the hub host; absent until first opened.
    #[serde(default, skip_serializing_if = "MarkviewData::is_empty")]
    pub markview: MarkviewData,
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
        // A directory is a Markdown collection root; it opens only in Markview.
        Ok(metadata) if metadata.is_dir() => Ok(
            match std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(path)
            {
                Ok(_) => "Directory available",
                Err(_) => "Unreadable",
            },
        ),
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
            stale: false,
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

// ---------------------------------------------------------------------------
// Owned local Markview sessions (R07).
//
// Drover drives only Markview's command line (`--serve`, `--annotate`,
// `--review`, `--annotations`); it stores no Markview token and uses no agent
// API. A session is bounded by one verified, resolved attachment root.
// ---------------------------------------------------------------------------

/// Sessions stop after this long without an open, reuse or review action.
pub const MARKVIEW_IDLE_MS: u64 = 30 * 60 * 1000;
/// Credential stores under HOME that may not be, or be inside, a Markview root.
const PRIVATE_HOME_DIRS: [&str; 6] = [".ssh", ".gnupg", ".aws", ".kube", ".config/gh", ".docker"];
const MARKVIEW_MAX_SESSIONS: usize = 24;
const MARKVIEW_MAX_CREATED: usize = 256;
const MARKVIEW_DETAIL_BYTES: usize = 2000;
/// The flags a usable Markview must advertise; there is no pinned version.
const MARKVIEW_FLAGS: [&str; 8] = [
    "--serve",
    "--annotate",
    "--daemon",
    "--review",
    "--annotations",
    "--recurse",
    "--port",
    "--no-open",
];
pub const MARKVIEW_MISSING: &str = "Markview missing or too old";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MarkviewKind {
    Serve,
    Review,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MarkviewVerdict {
    /// `approved`, `changes_requested` or `no_verdict`.
    pub outcome: String,
    /// `review_stdout`, `exit_code` or `annotations`.
    pub source: String,
    pub detail: String,
    pub decided_ms: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MarkviewSession {
    pub id: String,
    pub artifact_id: String,
    pub kind: MarkviewKind,
    /// The verified resolved attachment root: the only directory Markview may serve.
    pub root: String,
    /// The exact document or collection directory passed to Markview.
    pub target: String,
    pub collection: bool,
    pub annotate: bool,
    pub read_only: bool,
    #[serde(default)]
    pub notice: Option<String>,
    pub port: u16,
    pub pid: u32,
    #[serde(default)]
    pub process: Option<crate::process_identity::ProcessIdentity>,
    pub started_ms: u64,
    pub last_used_ms: u64,
    #[serde(default)]
    pub ended_ms: Option<u64>,
    #[serde(default)]
    pub ended_reason: Option<String>,
    #[serde(default)]
    pub verdict: Option<MarkviewVerdict>,
    /// Private file holding a review's stdout until its verdict is read.
    #[serde(default)]
    pub output: Option<String>,
    /// The execution host that owns the Markview process: `local` or a managed host.
    #[serde(default = "local_host")]
    pub host: String,
    /// How the owner's browser machine reaches a remote session. Absent for `local`.
    #[serde(default)]
    pub forward: Option<MarkviewForward>,
}
fn local_host() -> String {
    crate::state::LOCAL_HOST.to_string()
}
/// The same-port path from the owner's browser machine to a remote Markview. Markview
/// only annotates when the browser reaches it on the port it listens on, so the port
/// number is the same at both ends.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MarkviewForward {
    /// `running` (the hub started it), `command` (the owner runs `command`),
    /// `port_mismatch` or `failed`. The last two are the read-only page states.
    pub state: String,
    pub port: u16,
    /// The exact `ssh -L` command for the browser machine.
    pub command: String,
    pub detail: String,
    /// Hub-started forward only: the executable and exact arguments Drover ran.
    #[serde(default)]
    pub ssh_bin: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub process: Option<crate::process_identity::ProcessIdentity>,
}
impl MarkviewForward {
    fn public(&self) -> Self {
        Self {
            pid: 0,
            process: None,
            ssh_bin: String::new(),
            args: Vec::new(),
            ..self.clone()
        }
    }
}
impl MarkviewSession {
    /// The owner-facing view: no PID, process identity or state-directory path.
    pub fn public(&self) -> Self {
        Self {
            pid: 0,
            process: None,
            output: None,
            forward: self.forward.as_ref().map(MarkviewForward::public),
            ..self.clone()
        }
    }
    /// The key under which a root's `created_dirs` entry is kept: roots on other
    /// hosts are namespaced so they never collide with a hub-host path.
    pub fn created_key(&self) -> String {
        created_key(&self.host, &self.root)
    }
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }
    pub fn running(&self) -> bool {
        self.ended_ms.is_none()
    }
    /// The exact flags Markview must show in its argv for this session.
    pub fn expected_flags(&self) -> Vec<&'static str> {
        let mut flags = vec![match self.kind {
            MarkviewKind::Serve => "--serve",
            MarkviewKind::Review => "--review",
        }];
        if self.kind == MarkviewKind::Serve && self.annotate {
            flags.push("--annotate");
        }
        if self.collection {
            flags.push("--recurse");
        }
        flags
    }
}
pub const LOCAL_HOST: &str = crate::state::LOCAL_HOST;
pub fn created_key(host: &str, root: &str) -> String {
    if host == crate::state::LOCAL_HOST {
        root.to_string()
    } else {
        format!("{host}:{root}")
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MarkviewData {
    #[serde(default)]
    pub sessions: Vec<MarkviewSession>,
    /// Roots where Drover itself created `.markview/`. Recorded, never deleted.
    #[serde(default)]
    pub created_dirs: BTreeSet<String>,
}
impl MarkviewData {
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.created_dirs.is_empty()
    }
}

/// The verified boundary for one Markview session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkviewTarget {
    pub root: PathBuf,
    pub target: PathBuf,
    pub collection: bool,
}
/// Resolve an attached local artifact into its serving root. A directory is
/// its own root and opens as a recursive collection; a Markdown file is served
/// alone and its resolved parent directory is the root. The path is resolved
/// again here, so a symlink swapped in after attachment, or a `..` through a
/// link, can only select the exact object the attachment now resolves to; the
/// root is never an ancestor of that object's directory.
pub fn markview_target(
    host: &str,
    identity_path: &str,
    guard: &RootGuard,
) -> Result<MarkviewTarget> {
    anyhow::ensure!(
        host == "local",
        "Markview opens only artifacts on the hub host here; this artifact is on host {host}, whose spoke resolves and serves it."
    );
    markview_target_here(identity_path, guard)
}
/// The same checks for a path on the machine running this code: the hub for a
/// local artifact, or a spoke judging its own paths with its own HOME.
pub fn markview_target_here(identity_path: &str, guard: &RootGuard) -> Result<MarkviewTarget> {
    let attached = absolute_path(identity_path)?;
    let resolved = resolved_local_path(&attached).map_err(|e| {
        anyhow::anyhow!("Source unavailable: {e:#}. Restore access or detach the artifact.")
    })?;
    anyhow::ensure!(
        resolved == attached,
        "Source changed: {} now resolves to {}. Reattach the artifact before opening it.",
        attached.display(),
        resolved.display()
    );
    let metadata = match std::fs::symlink_metadata(&resolved) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!(
            "Source missing: {} does not exist. Restore it or detach the artifact.",
            resolved.display()
        ),
        Err(e) => bail!(
            "Source unreadable: {}: {e}. Restore access or detach the artifact.",
            resolved.display()
        ),
    };
    anyhow::ensure!(
        !metadata.file_type().is_symlink(),
        "Source changed: {} is now a symbolic link. Reattach the artifact before opening it.",
        resolved.display()
    );
    let (root, collection) = if metadata.is_dir() {
        (resolved.clone(), true)
    } else if metadata.is_file() {
        let markdown = resolved
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| {
                matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdown")
            });
        anyhow::ensure!(
            markdown,
            "Only Markdown documents and directories open in Markview: {}",
            resolved.display()
        );
        (
            resolved
                .parent()
                .context("document has no parent directory")?
                .to_path_buf(),
            false,
        )
    } else {
        bail!("Only Markdown documents and directories open in Markview")
    };
    anyhow::ensure!(
        root != Path::new("/") && resolved.starts_with(&root),
        "Refusing to serve the filesystem root"
    );
    let canonical = std::fs::canonicalize(&root).context("cannot verify the Markview root")?;
    anyhow::ensure!(
        canonical == root,
        "Source changed: the Markview root now resolves to {}. Reattach the artifact.",
        canonical.display()
    );
    guard.check(&root)?;
    Ok(MarkviewTarget {
        root,
        target: resolved,
        collection,
    })
}
/// Directories that must never become a Markview root.
#[derive(Debug, Clone, Default)]
pub struct RootGuard {
    pub home: Option<PathBuf>,
    /// HOME was unset or empty, so private folders cannot be told apart: refuse every root.
    pub home_unknown: bool,
    pub state_dir: Option<PathBuf>,
    /// Credential files the hub reads, such as the GitHub token file (canonical).
    pub credentials: Vec<PathBuf>,
}
/// Resolve a path as far as it exists: absolute, symlinks and aliases like `/var`
/// expanded. A missing file keeps its canonical parent and its own name.
fn canonical_or_parent(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|d| d.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    if let Ok(real) = std::fs::canonicalize(&absolute) {
        return real;
    }
    match (absolute.parent(), absolute.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent)
            .map(|p| p.join(name))
            .unwrap_or(absolute),
        _ => absolute,
    }
}
/// `path` with its directory resolved and its own name kept.
fn canonical_parent(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => canonical_or_parent(parent).join(name),
        _ => path.to_path_buf(),
    }
}

impl RootGuard {
    /// Guards every token file a hub here may read, whether or not it exists:
    /// the named one, `config_dir`'s, and the default tiers' (another hub's).
    pub fn from_environment(state_dir: &Path, config_dir: &Path) -> Self {
        Self::from_parts(
            std::env::var_os("HOME").map(PathBuf::from),
            state_dir,
            crate::github::named_tokens_file().into_iter().chain(
                [
                    config_dir.to_path_buf(),
                    crate::paths::Layout::resolve(None, None).config,
                ]
                .map(|dir| dir.join(crate::github::TOKENS_FILE)),
            ),
        )
    }
    pub fn from_parts(
        home: Option<PathBuf>,
        state_dir: &Path,
        token_files: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let home = home.filter(|h| !h.as_os_str().is_empty());
        Self {
            home_unknown: home.is_none(),
            home: home.map(|h| canonical_or_parent(&h)),
            state_dir: Some(canonical_or_parent(state_dir)),
            credentials: token_files
                .into_iter()
                .filter(|f| !f.as_os_str().is_empty())
                // A linked token file exposes both the link and what it names.
                .flat_map(|f| [canonical_or_parent(&f), canonical_parent(&f)])
                .collect(),
        }
    }
    pub fn check(&self, root: &Path) -> Result<()> {
        let refuse = |why: &str| {
            bail!(
                "Refusing to serve {}: {why}. Choose a narrower folder.",
                root.display()
            )
        };
        if root == Path::new("/") {
            return refuse("it is the filesystem root");
        }
        if self.home_unknown {
            return refuse("HOME is not set for the hub, so Drover cannot tell which folders are private; set HOME and restart the hub");
        }
        if root
            .components()
            .any(|c| c.as_os_str() == ".ssh" || c.as_os_str() == ".gnupg")
        {
            return refuse("it is inside a credentials directory");
        }
        if let Some(home) = &self.home {
            if home.starts_with(root) {
                return refuse("it is your home directory or contains it");
            }
            for private in PRIVATE_HOME_DIRS {
                let private = home.join(private);
                if private.starts_with(root) || root.starts_with(&private) {
                    return refuse("it contains or is inside a credentials directory");
                }
            }
        }
        if let Some(state) = &self.state_dir {
            if state.starts_with(root) || root.starts_with(state) {
                return refuse("it contains or is inside Drover's own state directory");
            }
        }
        if self.credentials.iter().any(|c| c.starts_with(root)) {
            return refuse("it contains a credentials file Drover reads");
        }
        Ok(())
    }
}

/// The Markview executable: `DROVER_MARKVIEW_BIN` (for isolated fixtures) or `markview` on PATH.
pub fn markview_binary() -> PathBuf {
    std::env::var_os("DROVER_MARKVIEW_BIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("markview"))
}
/// Probe behavior, not a version: the help text must offer every flag Drover uses.
pub fn markview_probe(bin: &Path, review: bool) -> Result<()> {
    let output = match run_bounded(bin, &["--help"], None, std::time::Duration::from_secs(5)) {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!(
            "{MARKVIEW_MISSING}: `{}` was not found on the hub host. Install Markview there and make it available on PATH.",
            bin.display()
        ),
        Err(e) => bail!("{MARKVIEW_MISSING}: `{}` did not run: {e}", bin.display()),
    };
    let help = format!("{}{}", output.stdout, output.stderr);
    let absent: Vec<_> = MARKVIEW_FLAGS
        .iter()
        .chain(review.then_some(&"--gate"))
        .filter(|f| {
            !help
                .split_whitespace()
                .any(|w| w.trim_end_matches(',') == **f)
        })
        .collect();
    anyhow::ensure!(
        absent.is_empty(),
        "{MARKVIEW_MISSING}: `{}` lacks {}. Install a current Markview on the hub host.",
        bin.display(),
        absent
            .iter()
            .map(|f| f.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}

pub struct BoundedOutput {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
}
/// Run a short command with a deadline and bounded output. The child is killed on timeout.
fn run_bounded(
    bin: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    limit: std::time::Duration,
) -> std::io::Result<BoundedOutput> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut command = Command::new(bin);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let mut child = command.spawn()?;
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(pipe) = pipe {
                let _ = pipe.take(64 * 1024).read_to_string(&mut text);
            }
            text
        })
    };
    let out = read(child.stdout.take().map(|p| Box::new(p) as _));
    let err = read(child.stderr.take().map(|p| Box::new(p) as _));
    let deadline = std::time::Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let Some(status) = status else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "timed out",
        ));
    };
    Ok(BoundedOutput {
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
        code: status.code(),
    })
}

/// Where comments will live for a root, and whether Drover may write there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentStore {
    /// Drover created `.markview/` during this call.
    pub created: bool,
    /// Why the session must be read-only, if it must.
    pub read_only: Option<String>,
}
/// Make the comment directory Markview will find first: `.markview/` at the
/// root. An existing directory is left alone and is never recorded as ours.
pub fn prepare_comment_store(root: &Path) -> CommentStore {
    use std::os::unix::fs::DirBuilderExt;
    let store = root.join(".markview");
    let unwritable = |why: String| CommentStore {
        created: false,
        read_only: Some(why),
    };
    match std::fs::symlink_metadata(&store) {
        Ok(m) if m.is_dir() => {
            if writable(&store) {
                CommentStore {
                    created: false,
                    read_only: None,
                }
            } else {
                unwritable(format!(
                    "{} is not writable, so comments cannot be saved",
                    store.display()
                ))
            }
        }
        Ok(_) => unwritable(format!(
            "{} exists but is not a directory, so comments cannot be saved",
            store.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::DirBuilder::new().mode(0o755).create(&store) {
                Ok(()) => CommentStore {
                    created: true,
                    read_only: None,
                },
                Err(e) => unwritable(format!(
                    "{} cannot be created ({e}), so comments cannot be saved",
                    root.display()
                )),
            }
        }
        Err(e) => unwritable(format!("{} is not accessible ({e})", store.display())),
    }
}
fn writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c is a valid NUL-terminated path for the duration of the call.
    unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

/// A free loopback port, found by binding port 0 and releasing it.
pub fn markview_free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).context("no free local port")?;
    Ok(listener.local_addr()?.port())
}
pub fn markview_port_open(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        std::time::Duration::from_millis(300),
    )
    .is_ok()
}
pub fn wait_for_port(port: u16, limit: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + limit;
    while std::time::Instant::now() < deadline {
        if markview_port_open(port) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

/// Arguments after the executable. `--daemon` is added only when serving.
pub fn markview_args(
    kind: MarkviewKind,
    target: &MarkviewTarget,
    annotate: bool,
    port: u16,
) -> Vec<String> {
    let mut args: Vec<String> = match kind {
        MarkviewKind::Serve => vec!["--serve".into()],
        MarkviewKind::Review => vec!["--review".into(), "--gate".into(), "--no-open".into()],
    };
    if kind == MarkviewKind::Serve && annotate {
        args.push("--annotate".into());
    }
    if target.collection {
        args.push("--recurse".into());
    }
    args.push("--port".into());
    args.push(port.to_string());
    args.push(target.target.to_string_lossy().into_owned());
    args
}

/// Start a background `--serve` and return its PID. The launcher exits only
/// after the server answers or fails, and says why on failure.
pub fn start_serve(bin: &Path, log_dir: &Path, args: &[String]) -> Result<u32> {
    std::fs::create_dir_all(log_dir).context("cannot create the Markview log directory")?;
    let mut all: Vec<&str> = vec!["--daemon"];
    all.extend(args.iter().map(String::as_str));
    let out = run_bounded(bin, &all, Some(log_dir), std::time::Duration::from_secs(15))
        .map_err(|e| anyhow::anyhow!("Markview did not start: {e}"))?;
    let said = format!("{}{}", out.stderr.trim(), out.stdout.trim());
    anyhow::ensure!(
        out.code == Some(0),
        "Markview refused to serve: {}",
        markview_reason(log_dir, &said, args)
    );
    let pid = out
        .stdout
        .split("pid ")
        .nth(1)
        .and_then(|rest| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse::<u32>()
                .ok()
        })
        .context("Markview did not report its process ID")?;
    Ok(pid)
}
/// The most specific failure text: the launcher's, else its log's.
fn markview_reason(log_dir: &Path, said: &str, args: &[String]) -> String {
    let port = args
        .iter()
        .position(|a| a == "--port")
        .and_then(|i| args.get(i + 1));
    let log = port
        .and_then(|p| {
            std::fs::read_to_string(log_dir.join(format!(".markview-serve-{p}.log"))).ok()
        })
        .unwrap_or_default();
    let text = if log.trim().is_empty() {
        said
    } else {
        log.trim()
    };
    bounded_text(text)
}
pub fn bounded_text(text: &str) -> String {
    let mut out: String = text.chars().take(MARKVIEW_DETAIL_BYTES).collect();
    out.retain(|c| !c.is_control() || c == '\n');
    out
}
pub fn markview_log_path(log_dir: &Path, port: u16) -> PathBuf {
    log_dir.join(format!(".markview-serve-{port}.log"))
}

/// What the recorded PID is now.
#[derive(Debug, PartialEq, Eq)]
pub enum ProcessCheck {
    /// Positively no such process.
    Gone,
    Match,
    /// Alive, but not the recorded session. Never signaled.
    Mismatch(String),
    /// The probe itself failed or timed out. The record is kept and nothing is signaled.
    Unknown(String),
}
enum Args {
    Found(String),
    NoProcess,
    Failed(String),
}
fn process_args(ps: &Path, pid: u32) -> Args {
    match run_bounded(
        ps,
        &["-ww", "-o", "args=", "-p", &pid.to_string()],
        None,
        std::time::Duration::from_secs(3),
    ) {
        Err(e) => Args::Failed(format!("process listing failed: {e}")),
        Ok(o) => {
            let text = o.stdout.trim().to_string();
            if !text.is_empty() {
                Args::Found(text)
            } else if o.code == Some(1) && o.stderr.trim().is_empty() {
                Args::NoProcess
            } else {
                Args::Failed(format!("process listing returned {:?}", o.code))
            }
        }
    }
}
impl MarkviewSession {
    /// Every argument after the program, in any order, with the target as `\0`.
    fn expected_arguments(&self) -> Vec<String> {
        let mut args: Vec<String> = self
            .expected_flags()
            .iter()
            .map(|s| s.to_string())
            .collect();
        if self.kind == MarkviewKind::Review {
            args.extend(["--gate".into(), "--no-open".into()]);
        }
        args.extend(["--port".into(), self.port.to_string(), "\0".into()]);
        args.sort();
        args
    }
}
/// Compare a process listing with the recorded session exactly: program, the
/// precise flag set, port and target. Extra or missing arguments never match.
fn argv_matches(session: &MarkviewSession, args: &str) -> bool {
    let marked = {
        // The target may contain spaces; replace it as one whole argument.
        let mut found = None;
        let mut from = 0;
        while let Some(i) = args[from..].find(&session.target) {
            let at = from + i;
            let end = at + session.target.len();
            let before = at == 0 || args.as_bytes()[at - 1] == b' ';
            let after = end == args.len() || args.as_bytes()[end] == b' ';
            if before && after {
                found = Some((at, end));
                break;
            }
            from = at + 1;
        }
        let Some((at, end)) = found else {
            return false;
        };
        format!("{}\0{}", &args[..at], &args[end..])
    };
    let tokens: Vec<&str> = marked.split_whitespace().collect();
    let first_flag = tokens
        .iter()
        .position(|t| t.starts_with("--") || *t == "\0");
    let Some(split) = first_flag else {
        return false;
    };
    let (program, rest) = tokens.split_at(split);
    let program_ok = (1..=2).contains(&program.len())
        && program.iter().any(|t| {
            Path::new(t)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains("markview"))
        });
    let mut rest: Vec<String> = rest.iter().map(|s| s.to_string()).collect();
    rest.sort();
    program_ok && rest == session.expected_arguments()
}
pub fn check_markview_process(session: &MarkviewSession) -> ProcessCheck {
    // DROVER_PS_BIN is a diagnostic/test override for the process-listing program.
    let ps = std::env::var_os("DROVER_PS_BIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ps"));
    check_markview_process_with(session, &ps)
}
/// Verify a PID's recorded start identity and full argv before anyone signals
/// it. A reused PID or a look-alike argv never matches; a failed probe is `Unknown`.
pub fn check_markview_process_with(session: &MarkviewSession, ps: &Path) -> ProcessCheck {
    // A PID recorded for another host means nothing here; never look it up or signal it.
    if session.host != crate::state::LOCAL_HOST {
        return ProcessCheck::Mismatch(format!(
            "session runs on host {}, not on this machine",
            session.host
        ));
    }
    let args = match process_args(ps, session.pid) {
        Args::Found(args) => args,
        Args::NoProcess => return ProcessCheck::Gone,
        Args::Failed(why) => return ProcessCheck::Unknown(why),
    };
    let Some(recorded) = &session.process else {
        return ProcessCheck::Mismatch(format!(
            "process {} has no recorded start identity",
            session.pid
        ));
    };
    match crate::process_identity::ProcessIdentity::read(session.pid) {
        Ok(now) if now.started == recorded.started && now.uid == recorded.uid => {}
        Ok(_) => {
            return ProcessCheck::Mismatch(format!(
                "process {} started at a different time than the recorded session",
                session.pid
            ))
        }
        Err(e) => return ProcessCheck::Unknown(format!("process identity unreadable: {e:#}")),
    }
    if argv_matches(session, &args) {
        ProcessCheck::Match
    } else {
        ProcessCheck::Mismatch(format!(
            "process {} is not the recorded Markview session for {} on port {}",
            session.pid, session.root, session.port
        ))
    }
}
/// Why a stop did not end the session.
#[derive(Debug)]
pub enum StopError {
    /// The PID is alive but is not the recorded session. Never signaled.
    Mismatch(String),
    /// The process listing failed, so nothing was verified or signaled. Retry.
    Unverified(String),
    /// Verified and signaled, but still running.
    NotExited(u32),
}
impl std::fmt::Display for StopError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Mismatch(why) => write!(f, "{why}; Drover did not signal it"),
            Self::Unverified(why) => {
                write!(
                    f,
                    "could not verify the process: {why}; Drover did not signal it. Try again."
                )
            }
            Self::NotExited(pid) => write!(f, "process {pid} did not exit after SIGKILL"),
        }
    }
}
impl std::error::Error for StopError {}
impl StopError {
    /// Whether the session record may be dropped: only a process that is not Drover's.
    pub fn record_may_end(&self) -> bool {
        matches!(self, Self::Mismatch(_))
    }
}
/// Stop a recorded session only if its PID still verifies. Returns false when it was
/// already gone.
pub fn stop_markview_process(session: &MarkviewSession) -> Result<bool, StopError> {
    stop_verified(session.pid, || check_markview_process(session))
}
/// Signal a PID only while `check` still says it is the recorded process.
fn stop_verified(pid: u32, check: impl Fn() -> ProcessCheck) -> Result<bool, StopError> {
    match check() {
        ProcessCheck::Gone => Ok(false),
        ProcessCheck::Mismatch(why) => Err(StopError::Mismatch(why)),
        ProcessCheck::Unknown(why) => Err(StopError::Unverified(why)),
        ProcessCheck::Match => {
            let target = pid as libc::pid_t;
            // SAFETY: the PID was just verified against the recorded identity.
            unsafe { libc::kill(target, libc::SIGTERM) };
            for round in 0..75 {
                std::thread::sleep(std::time::Duration::from_millis(40));
                if check() == ProcessCheck::Gone {
                    return Ok(true);
                }
                if round == 49 && check() == ProcessCheck::Match {
                    // SAFETY: re-verified immediately above.
                    unsafe { libc::kill(target, libc::SIGKILL) };
                }
            }
            Err(StopError::NotExited(pid))
        }
    }
}
/// Terminate a process Drover itself just spawned and could not finish starting.
pub fn kill_unfinished_start(pid: u32) {
    // SAFETY: the caller spawned this PID moments ago and still holds its handle or launcher output.
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
}
/// After the listener answers, confirm it is not reachable beyond loopback.
/// Markview documents that it binds 127.0.0.1 and has no bind flag to pass.
pub fn listener_is_loopback_only(port: u16) -> bool {
    // The address this host would use to reach the wider network, if any.
    let Ok(probe) = std::net::UdpSocket::bind("0.0.0.0:0") else {
        return true;
    };
    if probe.connect("192.0.2.1:9").is_err() {
        return true;
    }
    match probe.local_addr() {
        Ok(addr) if !addr.ip().is_loopback() && !addr.ip().is_unspecified() => {
            std::net::TcpStream::connect_timeout(
                &std::net::SocketAddr::new(addr.ip(), port),
                std::time::Duration::from_millis(500),
            )
            .is_err()
        }
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Remote source hosts (ticket 24). The spoke owns the Markview process on its
// host; the forward runs on the owner's browser machine on the same port number.
// ---------------------------------------------------------------------------

/// The exact `ssh -L` arguments the hub runs when it is the browser machine.
pub fn forward_args(target: &str, port: u16) -> Vec<String> {
    let mut args: Vec<String> = [
        "-N",
        "-T",
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=8",
        "-o",
        "ServerAliveInterval=5",
        "-o",
        "ServerAliveCountMax=2",
        "-L",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    args.push(format!("127.0.0.1:{port}:127.0.0.1:{port}"));
    args.push("--".to_string());
    args.push(target.to_string());
    args
}
/// The command to run on the browser machine when the hub is not that machine.
pub fn forward_command(target: &str, port: u16) -> String {
    format!("ssh -N -L 127.0.0.1:{port}:127.0.0.1:{port} -- {target}")
}
/// Whether nothing is bound to this loopback port on this machine.
pub fn port_is_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}
fn ps_binary() -> PathBuf {
    // DROVER_PS_BIN is a diagnostic/test override for the process-listing program.
    std::env::var_os("DROVER_PS_BIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ps"))
}
fn basename(token: &str) -> &str {
    Path::new(token)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
}
/// The listing must be the recorded executable followed by exactly the recorded arguments.
fn forward_argv_matches(forward: &MarkviewForward, listing: &str) -> bool {
    let tokens: Vec<&str> = listing.split_whitespace().collect();
    let n = forward.args.len();
    if forward.ssh_bin.is_empty() || tokens.len() <= n || tokens.len() > n + 2 {
        return false;
    }
    let (program, rest) = tokens.split_at(tokens.len() - n);
    rest.iter().zip(&forward.args).all(|(a, b)| a == b)
        && program
            .last()
            .is_some_and(|t| basename(t) == basename(&forward.ssh_bin))
}
/// Verify a hub-started forward's PID start identity and full argv before any signal.
pub fn check_forward_process(forward: &MarkviewForward) -> ProcessCheck {
    let listing = match process_args(&ps_binary(), forward.pid) {
        Args::Found(args) => args,
        Args::NoProcess => return ProcessCheck::Gone,
        Args::Failed(why) => return ProcessCheck::Unknown(why),
    };
    let Some(recorded) = &forward.process else {
        return ProcessCheck::Mismatch(format!(
            "process {} has no recorded start identity",
            forward.pid
        ));
    };
    match crate::process_identity::ProcessIdentity::read(forward.pid) {
        Ok(now) if now.started == recorded.started && now.uid == recorded.uid => {}
        Ok(_) => {
            return ProcessCheck::Mismatch(format!(
                "process {} started at a different time than the recorded forward",
                forward.pid
            ))
        }
        Err(e) => return ProcessCheck::Unknown(format!("process identity unreadable: {e:#}")),
    }
    if forward_argv_matches(forward, &listing) {
        ProcessCheck::Match
    } else {
        ProcessCheck::Mismatch(format!(
            "process {} is not the recorded forward on port {}",
            forward.pid, forward.port
        ))
    }
}
/// Stop only a forward Drover started and can still verify. `Ok(false)` means it was gone.
pub fn stop_forward(forward: &MarkviewForward) -> Result<bool, StopError> {
    if forward.pid == 0 {
        return Ok(false);
    }
    stop_verified(forward.pid, || check_forward_process(forward))
}
/// A forward that is not running, with the owner-facing reason.
pub fn forward_note(
    state: &str,
    target: &str,
    port: u16,
    detail: impl Into<String>,
) -> MarkviewForward {
    MarkviewForward {
        state: state.into(),
        port,
        command: forward_command(target, port),
        detail: bounded_text(&detail.into()),
        ssh_bin: String::new(),
        args: Vec::new(),
        pid: 0,
        process: None,
    }
}

/// Which processes listen on a loopback port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listeners {
    Pids(Vec<u32>),
    /// The platform tool is missing or failed, so ownership cannot be proven.
    Unknown,
}
pub fn listeners_with(bin: &Path, port: u16) -> Listeners {
    let spec = format!("-iTCP:{port}");
    match run_bounded(
        bin,
        &["-nP", &spec, "-sTCP:LISTEN", "-t"],
        None,
        std::time::Duration::from_secs(3),
    ) {
        // lsof exits 1 with no output when nothing matches.
        Ok(o) if o.code == Some(0) || (o.code == Some(1) && o.stdout.trim().is_empty()) => {
            Listeners::Pids(
                o.stdout
                    .lines()
                    .filter_map(|l| l.trim().parse::<u32>().ok())
                    .collect(),
            )
        }
        _ => Listeners::Unknown,
    }
}
fn listeners_on_port(port: u16) -> Listeners {
    // DROVER_LSOF_BIN is a diagnostic/test override for the listener-listing program.
    let bin = std::env::var_os("DROVER_LSOF_BIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("lsof"));
    listeners_with(&bin, port)
}
/// A reason the port cannot carry a new forward, or None. `ignore` is a PID whose
/// listener does not count (only a same-machine test fixture sets it).
pub fn port_conflict(port: u16, ignore: Option<u32>) -> Option<String> {
    if port_is_free(port) {
        return None;
    }
    if let Some(ignored) = ignore {
        match listeners_on_port(port) {
            // As in `listener_proof`, no listing is no evidence of another program.
            Listeners::Unknown => return None,
            Listeners::Pids(pids) if !pids.is_empty() && pids.iter().all(|p| *p == ignored) => {
                return None
            }
            Listeners::Pids(_) => {}
        }
    }
    Some(format!(
        "Read-only page: port {port} is already in use on this machine by another program, so the browser cannot reach Markview on the same port number as the source host, and annotate and review would not work. Free the port and open it again, or run the command below on a machine where it is free."
    ))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    /// The spawned ssh holds the listener.
    Owned,
    /// Another process holds it.
    Foreign,
    /// Nothing listens yet.
    Waiting,
    /// This platform cannot say who listens (no `lsof`), or the listener is the
    /// source host's own on a shared loopback in a test fixture.
    Unproven,
}
/// Whether the listener on `port` belongs to the spawned ssh `pid`.
pub fn listener_proof(port: u16, pid: u32, ignore: Option<u32>) -> Proof {
    match listeners_on_port(port) {
        Listeners::Unknown => Proof::Unproven,
        Listeners::Pids(mut pids) => {
            pids.retain(|p| Some(*p) != ignore);
            if pids.contains(&pid) {
                Proof::Owned
            } else if pids.is_empty() {
                if ignore.is_some() {
                    Proof::Unproven
                } else {
                    Proof::Waiting
                }
            } else {
                Proof::Foreign
            }
        }
    }
}

/// What a spoke returns when it opens or reuses a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteOpen {
    pub session: MarkviewSession,
    pub reused: bool,
    pub created_dir: bool,
    /// The spoke confirms any session the hub asked it to replace is stopped or gone.
    /// The hub keeps the old record when this is false.
    #[serde(default)]
    pub old_ended: bool,
}
/// What a spoke finds when it checks a session the hub recorded.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteCheck {
    /// `match`, `gone`, `mismatch` or `unknown`.
    pub state: String,
    pub detail: String,
    pub port_open: bool,
    #[serde(default)]
    pub verdict: Option<MarkviewVerdict>,
}
/// A failure kind the hub understands, with the message to show.
pub type SpokeFailure = (&'static str, String);

/// The file Markview's review output goes to: private, emptied, and made
/// private even when an earlier file of that name was wider.
fn open_review_output(path: &Path) -> std::io::Result<std::fs::File> {
    crate::durable::private_create(path, true)
}

fn session_id_ok(id: &str) -> bool {
    id.strip_prefix("mv_")
        .is_some_and(|h| (1..=32).contains(&h.len()) && h.chars().all(|c| c.is_ascii_hexdigit()))
}
/// Reject a hub-supplied session whose fields could not have come from this spoke.
pub fn spoke_session_sane(session: &MarkviewSession) -> bool {
    session_id_ok(&session.id)
        && session.pid > 0
        && session.port > 0
        && [&session.root, &session.target]
            .iter()
            .all(|p| Path::new(p).is_absolute() && p.len() <= crate::MAX_PATH_BYTES)
}
fn review_paths(state_dir: &Path, id: &str) -> (PathBuf, PathBuf) {
    let dir = state_dir.join("markview");
    (
        dir.join(format!("review-{id}.out")),
        dir.join(format!("review-{id}.code")),
    )
}
/// The spoke's view of one of its own sessions. The hub's record only names it.
fn as_local(session: &MarkviewSession) -> MarkviewSession {
    MarkviewSession {
        host: crate::state::LOCAL_HOST.into(),
        ..session.clone()
    }
}

/// Open or reuse a Markview session on this host, judging every path here.
pub fn spoke_open_markview(
    state_dir: &Path,
    path: &str,
    review: bool,
    port: Option<u16>,
    id: &str,
    reuse: Option<&MarkviewSession>,
) -> Result<RemoteOpen, SpokeFailure> {
    let fail = |e: anyhow::Error| ("markview", format!("{e:#}"));
    if !session_id_ok(id) {
        return Err(("bad_request", "invalid session id".into()));
    }
    let kind = if review {
        MarkviewKind::Review
    } else {
        MarkviewKind::Serve
    };
    let config_dir = crate::paths::Layout::resolve(None, crate::paths::state_dir_env()).config;
    let guard = RootGuard::from_environment(state_dir, &config_dir);
    let target = markview_target_here(path, &guard).map_err(fail)?;
    let bin = markview_binary();
    markview_probe(&bin, review).map_err(fail)?;
    let root = target.root.to_string_lossy().into_owned();
    let location = target.target.to_string_lossy().into_owned();
    // Confirmed only when the old session is positively stopped, gone or not Markview's.
    let mut old_ended = reuse.is_none();
    if let Some(old) = reuse.filter(|o| o.kind == kind && spoke_session_sane(o)) {
        let old = as_local(old);
        let same =
            old.target == location && old.root == root && old.collection == target.collection;
        match check_markview_process(&old) {
            ProcessCheck::Match if same && markview_port_open(old.port) => {
                return Ok(RemoteOpen {
                    session: old,
                    reused: true,
                    created_dir: false,
                    old_ended: false,
                })
            }
            ProcessCheck::Match => match stop_markview_process(&old) {
                Err(e) if !e.record_may_end() => {
                    return Err((
                        "unverified",
                        format!("Could not stop the stale Markview session: {e}"),
                    ))
                }
                _ => old_ended = true,
            },
            ProcessCheck::Unknown(why) => {
                return Err((
                    "unverified",
                    format!(
                    "Could not verify the existing Markview session: {why}. Try again in a moment."
                ),
                ))
            }
            ProcessCheck::Gone | ProcessCheck::Mismatch(_) => old_ended = true,
        }
    }
    let comments = prepare_comment_store(&target.root);
    if review {
        if let Some(why) = &comments.read_only {
            return Err(("markview", format!("Review needs to save comments, but {why}. Make the directory writable, or open it read-only instead.")));
        }
    }
    let annotate = comments.read_only.is_none();
    let mut notice = comments
        .read_only
        .as_ref()
        .map(|why| format!("Read-only session: {why}."));
    if comments.created {
        notice = Some(format!(
            "Comments are saved in {root}/.markview, which Drover created. Drover never deletes it."
        ));
    }
    let port = match port {
        Some(p) if !port_is_free(p) => {
            return Err((
                "port_in_use",
                format!("Port {p} is already in use on the source host."),
            ))
        }
        Some(p) => p,
        None => markview_free_port().map_err(fail)?,
    };
    let args = markview_args(kind, &target, annotate, port);
    let log_dir = state_dir.join("markview");
    let now = now_ms();
    let mut session = MarkviewSession {
        id: id.to_string(),
        artifact_id: String::new(),
        kind,
        root,
        target: location,
        collection: target.collection,
        annotate,
        read_only: !annotate,
        notice,
        port,
        pid: 0,
        process: None,
        started_ms: now,
        last_used_ms: now,
        ended_ms: None,
        ended_reason: None,
        verdict: None,
        output: None,
        host: crate::state::LOCAL_HOST.into(),
        forward: None,
    };
    session.pid = match kind {
        MarkviewKind::Serve => start_serve(&bin, &log_dir, &args).map_err(fail)?,
        MarkviewKind::Review => {
            use std::os::unix::fs::DirBuilderExt;
            use std::os::unix::process::CommandExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&log_dir)
                .map_err(|e| {
                    fail(anyhow::anyhow!(
                        "cannot create the Markview log directory: {e}"
                    ))
                })?;
            let (output, code) = review_paths(state_dir, id);
            let file = open_review_output(&output)
                .map_err(|e| fail(anyhow::anyhow!("cannot create review output: {e}")))?;
            let mut child = std::process::Command::new(&bin)
                .args(&args)
                .current_dir(&log_dir)
                .stdin(std::process::Stdio::null())
                .stdout(file)
                .stderr(std::process::Stdio::null())
                .process_group(0)
                .spawn()
                .map_err(|e| fail(anyhow::anyhow!("Markview did not start: {e}")))?;
            let pid = child.id();
            // A signal is a negative code so it can never approve.
            std::thread::spawn(move || {
                use std::os::unix::process::ExitStatusExt;
                if let Ok(status) = child.wait() {
                    let value = status.code().or_else(|| status.signal().map(|n| -n));
                    if let Some(value) = value {
                        let _ = std::fs::write(code, value.to_string());
                    }
                }
            });
            session.output = Some(output.to_string_lossy().into_owned());
            pid
        }
    };
    for attempt in 0..2 {
        session.process = crate::process_identity::ProcessIdentity::read(session.pid).ok();
        if session.process.is_some() {
            break;
        }
        if attempt == 0 {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    }
    if session.process.is_none() {
        kill_unfinished_start(session.pid);
        return Err(("markview", "Markview started, but Drover could not record its process identity, so it was stopped. Try again.".into()));
    }
    let problem = if !wait_for_port(port, std::time::Duration::from_secs(5)) {
        Some("not ready")
    } else if !listener_is_loopback_only(port) {
        Some("not loopback")
    } else if check_markview_process(&session) != ProcessCheck::Match {
        Some("unverified")
    } else {
        None
    };
    if let Some(problem) = problem {
        kill_unfinished_start(session.pid);
        return Err(("markview", match problem {
            "not loopback" => "Markview is reachable beyond the source host's loopback address, so Drover stopped it and handed out no link.".to_string(),
            "unverified" => "Markview started with a command line Drover could not verify against the expected flags, port and target, so it was stopped.".to_string(),
            _ => {
                let log = std::fs::read_to_string(markview_log_path(&log_dir, port))
                    .or_else(|_| std::fs::read_to_string(session.output.clone().unwrap_or_default()))
                    .unwrap_or_default();
                format!("Markview started but did not answer on port {port}. {}", bounded_text(log.trim()))
            }
        }));
    }
    Ok(RemoteOpen {
        session,
        reused: false,
        created_dir: comments.created,
        old_ended,
    })
}
/// Check a session the hub recorded; a finished review also yields its verdict.
pub fn spoke_check_markview(state_dir: &Path, session: &MarkviewSession) -> RemoteCheck {
    let local = as_local(session);
    let (state, detail) = match check_markview_process(&local) {
        ProcessCheck::Match => ("match", String::new()),
        ProcessCheck::Gone => ("gone", String::new()),
        ProcessCheck::Mismatch(why) => ("mismatch", why),
        ProcessCheck::Unknown(why) => ("unknown", why),
    };
    let verdict = (state == "gone" && session.kind == MarkviewKind::Review).then(|| {
        let (output, code) = review_paths(state_dir, &session.id);
        let stdout = std::fs::read_to_string(output).unwrap_or_default();
        let code = std::fs::read_to_string(code)
            .ok()
            .and_then(|c| c.trim().parse::<i32>().ok());
        review_verdict(&stdout, code, || {
            markview_annotations(&markview_binary(), Path::new(&session.target))
        })
    });
    RemoteCheck {
        state: state.into(),
        detail,
        port_open: state == "match" && markview_port_open(session.port),
        verdict,
    }
}
/// Stop a session only after the spoke verifies its start identity and exact argv.
pub fn spoke_stop_markview(
    state_dir: &Path,
    session: &MarkviewSession,
) -> Result<&'static str, SpokeFailure> {
    let outcome = match stop_markview_process(&as_local(session)) {
        Ok(true) => Ok("stopped"),
        Ok(false) => Ok("gone"),
        Err(StopError::Mismatch(_)) => Ok("mismatch"),
        Err(e @ StopError::Unverified(_)) => Err(("unverified", e.to_string())),
        Err(e) => Err(("not_exited", e.to_string())),
    };
    if outcome.is_ok() && session_id_ok(&session.id) {
        // The review's output may hold annotations; nothing needs it once the session is over.
        let (output, code) = review_paths(state_dir, &session.id);
        let _ = std::fs::remove_file(output);
        let _ = std::fs::remove_file(code);
    }
    outcome
}

/// Read a review's outcome. Approval needs exit code 0 AND an approving final
/// `Review:` line. Any other exit (1, a signal as a negative code, unknown after a
/// hub restart) never approves; changes requested is honored from either source.
/// With the code unknown, `--annotations` may confirm an approving line. Anything
/// else is reported as an unknown verdict.
pub fn review_verdict(
    stdout: &str,
    exit: Option<i32>,
    annotations: impl FnOnce() -> String,
) -> MarkviewVerdict {
    let now = now_ms();
    let lowered = stdout.to_ascii_lowercase();
    let line = lowered
        .lines()
        .filter_map(|line| {
            let line = line.trim().strip_prefix("review:")?.trim();
            if line.starts_with("approved") {
                Some("approved")
            } else if line.starts_with("changes requested") {
                Some("changes_requested")
            } else {
                None
            }
        })
        .next_back();
    let detail = bounded_text(stdout.trim());
    let verdict = |outcome: &str, source: &str, detail: String| MarkviewVerdict {
        outcome: outcome.into(),
        source: source.into(),
        detail,
        decided_ms: now,
    };
    match (line, exit) {
        (Some("changes_requested"), _) => verdict("changes_requested", "review_stdout", detail),
        (Some(_), Some(2)) => verdict(
            "changes_requested",
            "exit_code",
            format!("Output and exit code disagree; treating as changes requested. {detail}"),
        ),
        (None, Some(2)) => verdict("changes_requested", "exit_code", detail),
        (Some("approved"), Some(0)) => verdict("approved", "review_stdout", detail),
        (Some("approved"), None) => {
            let notes = annotations();
            if notes.lines().any(|l| l.trim() == "No open annotations in the reviewed collection.") {
                verdict("approved", "annotations", bounded_text(notes.trim()))
            } else {
                verdict(
                    "no_verdict",
                    "annotations",
                    format!("Verdict unknown. {}", bounded_text(notes.trim())),
                )
            }
        }
        (Some(_), Some(code)) => verdict(
            "no_verdict",
            "exit_code",
            format!("Verdict unknown: Markview ended with code {code}, so its output is not trusted. {detail}"),
        ),
        _ => verdict(
            "no_verdict",
            "annotations",
            format!("Verdict unknown. {}", bounded_text(annotations().trim())),
        ),
    }
}
/// `--annotations` for a root or document: the fallback evidence for a review.
pub fn markview_annotations(bin: &Path, target: &Path) -> String {
    let path = target.to_string_lossy().into_owned();
    match run_bounded(
        bin,
        &["--annotations", &path],
        None,
        std::time::Duration::from_secs(10),
    ) {
        Ok(o) if o.code == Some(0) => o.stdout,
        Ok(o) => format!("Annotations unavailable: {}", o.stderr),
        Err(e) => format!("Annotations unavailable: {e}"),
    }
}

impl Store {
    pub fn markview_sessions(&self) -> &[MarkviewSession] {
        &self.data.artifact_data.markview.sessions
    }
    pub fn markview_session(&self, id: &str) -> Option<MarkviewSession> {
        self.markview_sessions()
            .iter()
            .find(|s| s.id == id)
            .cloned()
    }
    pub fn markview_created_dir(&self, root: &str) -> bool {
        self.data.artifact_data.markview.created_dirs.contains(root)
    }
    /// The local file or directory an artifact's current identity names.
    pub fn markview_source(&self, artifact_id: &str) -> Result<(String, String)> {
        let id = self
            .canonical_artifact_id(artifact_id)
            .context("unknown artifact")?;
        let artifact = self
            .data
            .artifact_data
            .artifacts
            .iter()
            .find(|a| a.id == id)
            .context("unknown artifact")?;
        match &artifact.identity {
            ArtifactIdentity::File { host, path } => Ok((host.clone(), path.clone())),
            // A remote path stays unresolved on the hub by design; its spoke resolves and
            // verifies it when the session opens.
            ArtifactIdentity::UnresolvedFile { host, path } if host != crate::state::LOCAL_HOST => {
                Ok((host.clone(), path.clone()))
            }
            ArtifactIdentity::UnresolvedFile { host, path } => bail!(
                "Source unverified: {host}:{path} could not be resolved. Restore access, then reattach the artifact."
            ),
            _ => bail!("Only file artifacts open in Markview; URL artifacts keep their links"),
        }
    }
    /// Record a new session and, once, that Drover created this root's `.markview/`.
    pub fn markview_record(&mut self, session: MarkviewSession, created_dir: bool) -> Result<()> {
        self.artifact_transaction(|s| {
            let data = &mut s.data.artifact_data.markview;
            if created_dir {
                data.created_dirs.insert(session.created_key());
                while data.created_dirs.len() > MARKVIEW_MAX_CREATED {
                    let first = data.created_dirs.iter().next().cloned();
                    if let Some(first) = first {
                        data.created_dirs.remove(&first);
                    }
                }
            }
            data.sessions.push(session);
            // Keep every running session; drop the oldest ended ones past the cap.
            while data.sessions.len() > MARKVIEW_MAX_SESSIONS {
                let Some(i) = data.sessions.iter().position(|s| !s.running()) else {
                    break;
                };
                data.sessions.remove(i);
            }
            Ok(())
        })
    }
    /// Record that Drover created `.markview/` at a root, even if the start then fails.
    pub fn markview_note_created(&mut self, root: &str) -> Result<()> {
        self.artifact_transaction(|s| {
            let dirs = &mut s.data.artifact_data.markview.created_dirs;
            dirs.insert(root.to_string());
            while dirs.len() > MARKVIEW_MAX_CREATED {
                let first = dirs.iter().next().cloned();
                if let Some(first) = first {
                    dirs.remove(&first);
                }
            }
            Ok(())
        })
    }
    pub fn markview_touch(&mut self, id: &str) -> Result<()> {
        self.artifact_transaction(|s| {
            let session = s
                .data
                .artifact_data
                .markview
                .sessions
                .iter_mut()
                .find(|x| x.id == id)
                .context("unknown Markview session")?;
            session.last_used_ms = now_ms();
            Ok(())
        })
    }
    /// Replace a session's forward record.
    pub fn markview_set_forward(
        &mut self,
        id: &str,
        forward: Option<MarkviewForward>,
    ) -> Result<()> {
        self.artifact_transaction(|s| {
            let session = s
                .data
                .artifact_data
                .markview
                .sessions
                .iter_mut()
                .find(|x| x.id == id)
                .context("unknown Markview session")?;
            session.forward = forward;
            Ok(())
        })
    }
    /// End a session's record. A serve session disappears; a review keeps its verdict.
    pub fn markview_end(
        &mut self,
        id: &str,
        reason: &str,
        verdict: Option<MarkviewVerdict>,
    ) -> Result<()> {
        self.artifact_transaction(|s| {
            let data = &mut s.data.artifact_data.markview;
            let Some(i) = data.sessions.iter().position(|x| x.id == id) else {
                return Ok(());
            };
            if data.sessions[i].ended_ms.is_some() {
                return Ok(());
            }
            if data.sessions[i].kind == MarkviewKind::Serve {
                data.sessions.remove(i);
            } else {
                let session = &mut data.sessions[i];
                session.ended_ms = Some(now_ms());
                session.ended_reason = Some(reason.into());
                if session.verdict.is_none() {
                    session.verdict = verdict;
                }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn target(host: &str, path: &str) -> Result<MarkviewTarget> {
        markview_target(host, path, &RootGuard::default())
    }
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

    // ---- Markview sessions (synthetic filesystem and processes) ----
    fn real(dir: &tempfile::TempDir) -> PathBuf {
        std::fs::canonicalize(dir.path()).unwrap()
    }
    #[test]
    fn markview_roots_are_the_verified_resolved_attachment_and_never_a_parent() {
        let dir = tempfile::tempdir().unwrap();
        let base = real(&dir);
        std::fs::create_dir_all(base.join("docs/sub")).unwrap();
        std::fs::create_dir_all(base.join("elsewhere")).unwrap();
        std::fs::write(base.join("docs/a.md"), "# a").unwrap();
        std::fs::write(base.join("docs/note.txt"), "x").unwrap();
        std::fs::write(base.join("elsewhere/secret.md"), "# s").unwrap();
        std::os::unix::fs::symlink(base.join("elsewhere"), base.join("docs/link")).unwrap();
        let file = target("local", base.join("docs/a.md").to_str().unwrap()).unwrap();
        assert_eq!(file.root, base.join("docs"));
        assert!(!file.collection);
        let collection = target("local", base.join("docs").to_str().unwrap()).unwrap();
        assert_eq!(
            (collection.root.clone(), collection.collection),
            (base.join("docs"), true)
        );
        // Traversal through a symlink resolves to the file's real directory, which becomes
        // its own root; nothing above it is ever the root.
        let through = target(
            "local",
            &format!("{}/docs/link/../elsewhere/secret.md", base.display()),
        );
        let message = format!("{:#}", through.unwrap_err());
        assert!(message.contains("Source changed"), "{message}");
        let direct = target("local", base.join("elsewhere/secret.md").to_str().unwrap()).unwrap();
        assert_eq!(direct.root, base.join("elsewhere"));
        // A symlink attached as itself no longer matches its resolved identity.
        let linked = target("local", base.join("docs/link").to_str().unwrap());
        assert!(format!("{:#}", linked.unwrap_err()).contains("Source changed"));
        assert!(target("local", "/").is_err());
        let text = target("local", base.join("docs/note.txt").to_str().unwrap());
        assert!(format!("{:#}", text.unwrap_err()).contains("Only Markdown"));
        let missing = target("local", base.join("docs/gone.md").to_str().unwrap());
        assert!(format!("{:#}", missing.unwrap_err()).contains("Source missing"));
        let remote = target("devbox", "/x/a.md");
        assert!(format!("{:#}", remote.unwrap_err()).contains("only artifacts on the hub host"));
        // The attachment is swapped for a symlink after attaching.
        std::fs::remove_file(base.join("docs/a.md")).unwrap();
        std::os::unix::fs::symlink(base.join("elsewhere/secret.md"), base.join("docs/a.md"))
            .unwrap();
        let swapped = target("local", base.join("docs/a.md").to_str().unwrap());
        assert!(format!("{:#}", swapped.unwrap_err()).contains("Source changed"));
    }
    #[test]
    fn comments_live_in_a_drover_created_markview_directory_or_the_session_is_read_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let base = real(&dir);
        let first = prepare_comment_store(&base);
        assert_eq!((first.created, first.read_only.clone()), (true, None));
        assert!(base.join(".markview").is_dir());
        let again = prepare_comment_store(&base);
        assert_eq!(
            (again.created, again.read_only),
            (false, None),
            "existing is not ours"
        );
        let locked = base.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let readonly = prepare_comment_store(&locked);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!readonly.created && readonly.read_only.is_some_and(|w| w.contains("cannot")));
        assert!(!locked.join(".markview").exists());
    }
    #[test]
    fn review_verdicts_come_from_stdout_then_exit_code_then_annotations() {
        let never = || panic!("annotations are only the last resort");
        let v = review_verdict("Review: approved (0 open comments)\n", Some(0), never);
        assert_eq!(
            (v.outcome.as_str(), v.source.as_str()),
            ("approved", "review_stdout")
        );
        let v = review_verdict("Review: changes requested (2 open)", Some(2), never);
        assert_eq!(
            (v.outcome.as_str(), v.source.as_str()),
            ("changes_requested", "review_stdout")
        );
        let v = review_verdict("", Some(2), never);
        assert_eq!(
            (v.outcome.as_str(), v.source.as_str()),
            ("changes_requested", "exit_code")
        );
        let v = review_verdict("", Some(0), || "none".into());
        assert_eq!(v.outcome, "no_verdict", "exit 0 alone is not an approval");
        let v = review_verdict("Review: approved", Some(2), never);
        assert_eq!(
            v.outcome, "changes_requested",
            "disagreement never approves"
        );
        let v = review_verdict("garbage", None, || "1 open comment".into());
        assert_eq!(
            (v.outcome.as_str(), v.source.as_str()),
            ("no_verdict", "annotations")
        );
        assert!(v.detail.contains("Verdict unknown") && v.detail.contains("1 open comment"));
        // After a hub restart the code is unknown: annotations may confirm an approving line.
        let v = review_verdict("Review: approved", None, || {
            "No open annotations in the reviewed collection.".into()
        });
        assert_eq!(
            (v.outcome.as_str(), v.source.as_str()),
            ("approved", "annotations")
        );
    }
    #[test]
    fn markview_probe_reports_a_missing_or_too_old_binary_without_a_version() {
        let dir = tempfile::tempdir().unwrap();
        let missing = markview_probe(&dir.path().join("markview"), false)
            .unwrap_err()
            .to_string();
        assert!(
            missing.contains(MARKVIEW_MISSING) && missing.contains("not found"),
            "{missing}"
        );
        let old = script(dir.path(), "old", "echo 'Usage: markview --serve --port'");
        let message = markview_probe(&old, false).unwrap_err().to_string();
        assert!(
            message.contains(MARKVIEW_MISSING) && message.contains("--daemon"),
            "{message}"
        );
        let new = script(
            dir.path(),
            "new",
            &format!("echo '{}'", MARKVIEW_FLAGS.join(" ")),
        );
        markview_probe(&new, false).unwrap();
        let gate = markview_probe(&new, true).unwrap_err().to_string();
        assert!(
            gate.contains(MARKVIEW_MISSING) && gate.contains("--gate"),
            "{gate}"
        );
    }
    #[test]
    fn a_stop_never_signals_a_process_that_is_not_the_recorded_session() {
        let mut other = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let session = MarkviewSession {
            id: "mv_test".into(),
            artifact_id: "a".into(),
            kind: MarkviewKind::Serve,
            root: "/tmp/root".into(),
            target: "/tmp/root/a.md".into(),
            collection: false,
            annotate: true,
            read_only: false,
            notice: None,
            port: 45999,
            pid: other.id(),
            process: crate::process_identity::ProcessIdentity::read(other.id()).ok(),
            started_ms: 0,
            last_used_ms: 0,
            ended_ms: None,
            ended_reason: None,
            verdict: None,
            output: None,
            host: "local".into(),
            forward: None,
        };
        assert!(matches!(
            check_markview_process(&session),
            ProcessCheck::Mismatch(_)
        ));
        let error = stop_markview_process(&session).unwrap_err().to_string();
        assert!(error.contains("did not signal"), "{error}");
        assert!(
            other.try_wait().unwrap().is_none(),
            "the unrelated process must survive"
        );
        other.kill().unwrap();
        other.wait().unwrap();
        assert_eq!(check_markview_process(&session), ProcessCheck::Gone);
        assert!(!stop_markview_process(&session).unwrap());
    }

    #[test]
    fn a_review_is_approved_only_by_exit_zero_and_the_last_approving_line() {
        let unknown = || "1 open comment".to_string();
        for exit in [Some(1), Some(137), None] {
            let v = review_verdict("Review: approved (0 open comments)", exit, unknown);
            assert_ne!(v.outcome, "approved", "exit {exit:?} must never approve");
        }
        let v = review_verdict(
            "Review: approved\nReview: changes requested (1 open)",
            Some(0),
            unknown,
        );
        assert_eq!(
            v.outcome, "changes_requested",
            "the last Review line decides"
        );
        let v = review_verdict(
            "Review: changes requested\nReview: approved",
            Some(0),
            unknown,
        );
        assert_eq!(v.outcome, "approved");
    }

    fn session_for(pid: u32, port: u16, target: &str) -> MarkviewSession {
        MarkviewSession {
            id: "mv_t".into(),
            artifact_id: "a".into(),
            kind: MarkviewKind::Serve,
            root: "/tmp".into(),
            target: target.into(),
            collection: false,
            annotate: true,
            read_only: false,
            notice: None,
            port,
            pid,
            process: crate::process_identity::ProcessIdentity::read(pid).ok(),
            started_ms: 0,
            last_used_ms: 0,
            ended_ms: None,
            ended_reason: None,
            verdict: None,
            output: None,
            host: "local".into(),
            forward: None,
        }
    }
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        crate::write_script(&path, &format!("#!/bin/sh\n{body}\n"));
        path
    }
    #[test]
    fn a_failed_or_hung_process_listing_is_unknown_never_gone() {
        let dir = tempfile::tempdir().unwrap();
        let session = session_for(std::process::id(), 45001, "/tmp/a.md");
        let broken = script(dir.path(), "ps", "echo boom >&2; exit 3");
        assert!(matches!(
            check_markview_process_with(&session, &broken),
            ProcessCheck::Unknown(_)
        ));
        let missing = dir.path().join("no-such-ps");
        assert!(matches!(
            check_markview_process_with(&session, &missing),
            ProcessCheck::Unknown(_)
        ));
        let hung = script(dir.path(), "slow", "sleep 20");
        assert!(matches!(
            check_markview_process_with(&session, &hung),
            ProcessCheck::Unknown(_)
        ));
        let none = script(dir.path(), "none", "exit 1");
        assert_eq!(
            check_markview_process_with(&session, &none),
            ProcessCheck::Gone
        );
    }
    #[test]
    fn argv_must_match_exactly_and_start_identity_is_required() {
        let mut session = session_for(1, 45002, "/srv/my docs/a.md");
        let exact =
            "/usr/bin/python3 /x/markview --serve --annotate --port 45002 /srv/my docs/a.md";
        assert!(argv_matches(&session, exact));
        assert!(argv_matches(
            &session,
            "/x/markview /srv/my docs/a.md --port 45002 --annotate --serve"
        ));
        for lookalike in [
            "/x/markview --serve --annotate --port 45002 --host 0.0.0.0 /srv/my docs/a.md",
            "/x/markview --serve --port 45002 /srv/my docs/a.md",
            "/x/markview --serve --annotate --port 45003 /srv/my docs/a.md",
            "/x/markview --serve --annotate --port 45002 /srv/my docs/a.md.bak",
            "/x/other --serve --annotate --port 45002 /srv/my docs/a.md",
            "/x/markview --serve --annotate --port 45002 /srv/my",
            "/x/markview --serve --annotate --recurse --port 45002 /srv/my docs/a.md",
        ] {
            assert!(!argv_matches(&session, lookalike), "{lookalike}");
        }
        session.process = None;
        session.pid = std::process::id();
        assert!(
            matches!(check_markview_process(&session), ProcessCheck::Mismatch(m) if m.contains("no recorded start identity"))
        );
    }
    #[test]
    fn a_reused_pid_with_a_different_start_time_never_matches() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let mut session = session_for(child.id(), 45003, "/tmp/a.md");
        session.process.as_mut().unwrap().started[0] += 7;
        assert!(
            matches!(check_markview_process(&session), ProcessCheck::Mismatch(m) if m.contains("different time"))
        );
        assert!(stop_markview_process(&session).is_err());
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
    }
    #[test]
    fn roots_that_expose_the_home_state_or_credentials_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let base = real(&dir);
        let home = base.join("home");
        let state = base.join("state");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join("notes")).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(home.join("README.md"), "#").unwrap();
        std::fs::write(home.join("notes/a.md"), "#").unwrap();
        std::fs::write(home.join(".ssh/x.md"), "#").unwrap();
        std::fs::write(state.join("n.md"), "#").unwrap();
        std::fs::write(base.join("tokens.json"), "{}").unwrap();
        std::fs::write(base.join("loose.md"), "#").unwrap();
        let guard = RootGuard {
            home: Some(home.clone()),
            home_unknown: false,
            state_dir: Some(state.clone()),
            credentials: vec![base.join("tokens.json")],
        };
        let open = |p: PathBuf| markview_target("local", p.to_str().unwrap(), &guard);
        for refused in [
            home.join("README.md"),
            home.clone(),
            base.clone(),
            base.join("loose.md"),
            home.join(".ssh/x.md"),
            state.join("n.md"),
            state.clone(),
        ] {
            let message = format!("{:#}", open(refused.clone()).unwrap_err());
            assert!(
                message.contains("Choose a narrower folder"),
                "{}: {message}",
                refused.display()
            );
        }
        assert!(open(home.join("notes")).is_ok());
        assert!(open(home.join("notes/a.md")).is_ok());
    }
    #[test]
    fn a_wildcard_listener_is_not_loopback_only() {
        let wide = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        let port = wide.local_addr().unwrap().port();
        let local = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        assert!(listener_is_loopback_only(
            local.local_addr().unwrap().port()
        ));
        // Only meaningful when the host has a non-loopback address.
        let has_lan = std::net::UdpSocket::bind("0.0.0.0:0")
            .and_then(|s| s.connect("192.0.2.1:9").map(|_| s))
            .and_then(|s| s.local_addr())
            .is_ok_and(|a| !a.ip().is_loopback() && !a.ip().is_unspecified());
        if has_lan {
            assert!(!listener_is_loopback_only(port));
        }
    }

    #[test]
    fn a_linked_token_file_guards_the_folder_holding_the_link() {
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let [home, config, elsewhere] = ["home", "config", "elsewhere"].map(|d| base.join(d));
        for dir in [&home, &config, &elsewhere] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(elsewhere.join("real.json"), "{}").unwrap();
        let link = config.join(crate::github::TOKENS_FILE);
        std::os::unix::fs::symlink(elsewhere.join("real.json"), &link).unwrap();
        let guard = RootGuard::from_parts(Some(home), &base.join("state"), [link]);
        assert!(guard.check(&config).is_err());
        assert!(guard.check(&elsewhere).is_err());
    }

    #[test]
    fn the_token_file_guard_resolves_relative_symlinked_and_missing_paths() {
        let dir = tempfile::tempdir().unwrap();
        let base = real(&dir);
        let docs = base.join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("a.md"), "#").unwrap();
        std::fs::write(docs.join("tokens.json"), "{}").unwrap();
        std::os::unix::fs::symlink(&docs, base.join("alias")).unwrap();
        let state = base.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let home = base.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let denied = |token: PathBuf| {
            let guard = RootGuard::from_parts(Some(home.clone()), &state, Some(token));
            markview_target("local", docs.join("a.md").to_str().unwrap(), &guard).is_err()
        };
        assert!(denied(base.join("alias/tokens.json")), "symlink alias");
        assert!(
            denied(base.join("docs/../alias/tokens.json")),
            "dot-dot through an alias"
        );
        assert!(
            denied(base.join("alias/not-yet.json")),
            "a missing file keeps its resolved parent"
        );
        let relative = pathdiff(&base.join("alias/tokens.json"));
        assert!(denied(relative), "a relative path");
        assert!(!denied(base.join("elsewhere.json")));
        // /var vs /private/var style aliasing of the token path itself.
        let raw = dir.path().join("docs/tokens.json");
        assert!(denied(raw));
    }
    fn pathdiff(target: &Path) -> PathBuf {
        let cwd = std::env::current_dir().unwrap();
        let mut up = PathBuf::new();
        for _ in cwd.components().skip(1) {
            up.push("..");
        }
        up.join(target.strip_prefix("/").unwrap())
    }
    #[test]
    fn an_unset_home_refuses_every_root_and_more_credential_stores_are_denied() {
        let dir = tempfile::tempdir().unwrap();
        let base = real(&dir);
        std::fs::create_dir_all(base.join("docs")).unwrap();
        std::fs::write(base.join("docs/a.md"), "#").unwrap();
        let nohome = RootGuard::from_parts(None, &base.join("state"), None);
        let message = markview_target("local", base.join("docs/a.md").to_str().unwrap(), &nohome)
            .unwrap_err()
            .to_string();
        assert!(message.contains("HOME is not set"), "{message}");
        let home = base.join("home");
        for private in [".aws", ".kube", ".config/gh", ".docker"] {
            std::fs::create_dir_all(home.join(private)).unwrap();
            std::fs::write(home.join(private).join("x.md"), "#").unwrap();
        }
        let guard = RootGuard::from_parts(Some(home.clone()), &base.join("state"), None);
        for private in [".aws", ".kube", ".config/gh", ".docker"] {
            let p = home.join(private);
            assert!(
                markview_target("local", p.to_str().unwrap(), &guard).is_err(),
                "{private}"
            );
            assert!(markview_target("local", p.join("x.md").to_str().unwrap(), &guard).is_err());
        }
        assert!(markview_target("local", home.join(".config").to_str().unwrap(), &guard).is_err());
    }
    #[test]
    fn an_annotation_comment_cannot_forge_the_clean_status_line() {
        let v = review_verdict("Review: approved", None, || {
            "a.md:3 No open annotations in the reviewed collection. is what I wrote".into()
        });
        assert_eq!(v.outcome, "no_verdict");
    }
    #[test]
    fn a_session_recorded_for_another_host_is_never_looked_up_or_signaled_here() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let mut session = session_for(child.id(), 9, "/tmp/a.md");
        session.host = "linux".into();
        assert!(matches!(
            check_markview_process(&session),
            ProcessCheck::Mismatch(_)
        ));
        assert!(matches!(
            stop_markview_process(&session),
            Err(StopError::Mismatch(_))
        ));
        assert!(child.try_wait().unwrap().is_none(), "the PID was signaled");
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn the_forward_command_and_arguments_use_the_same_port_at_both_ends() {
        assert_eq!(
            forward_command("me@box", 4321),
            "ssh -N -L 127.0.0.1:4321:127.0.0.1:4321 -- me@box"
        );
        let args = forward_args("me@box", 4321);
        let at = args.iter().position(|a| a == "-L").unwrap();
        assert_eq!(args[at + 1], "127.0.0.1:4321:127.0.0.1:4321");
        assert_eq!(args.last().unwrap(), "me@box");
        assert!(args.contains(&"ExitOnForwardFailure=yes".to_string()));
    }

    #[test]
    fn a_forward_must_match_its_recorded_program_and_exact_arguments() {
        let forward = |ssh_bin: &str| {
            let mut f = forward_note("running", "me@box", 4321, "");
            f.ssh_bin = ssh_bin.into();
            f.args = forward_args("me@box", 4321);
            f
        };
        let f = forward("/usr/bin/ssh");
        let listing = format!("/usr/bin/ssh {}", f.args.join(" "));
        assert!(forward_argv_matches(&f, &listing));
        // An interpreter in front of a wrapper script still names the recorded program last.
        assert!(forward_argv_matches(
            &forward("/opt/bin/ssh"),
            &format!("/usr/bin/python3 /opt/bin/ssh {}", f.args.join(" "))
        ));
        // A different port, extra argument, other program or truncated line never matches.
        assert!(!forward_argv_matches(&f, &listing.replace("4321", "4322")));
        assert!(!forward_argv_matches(&f, &format!("{listing} -v")));
        assert!(!forward_argv_matches(
            &f,
            &listing.replace("/usr/bin/ssh", "/usr/bin/sleep")
        ));
        assert!(!forward_argv_matches(&f, "/usr/bin/ssh -N"));
        assert!(!forward_argv_matches(&forward(""), &listing));
    }

    #[test]
    fn a_forward_stop_never_signals_a_process_that_is_not_the_recorded_forward() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let mut f = forward_note("running", "me@box", 4321, "");
        f.ssh_bin = "sleep".into();
        f.args = forward_args("me@box", 4321);
        f.pid = child.id();
        f.process = crate::process_identity::ProcessIdentity::read(child.id()).ok();
        assert!(matches!(stop_forward(&f), Err(StopError::Mismatch(_))));
        f.process = None;
        assert!(matches!(stop_forward(&f), Err(StopError::Mismatch(_))));
        assert!(child.try_wait().unwrap().is_none(), "the PID was signaled");
        // A forward Drover never started (no PID) has nothing to stop.
        f.pid = 0;
        assert!(matches!(stop_forward(&f), Ok(false)));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn a_spoke_refuses_sessions_it_could_not_have_started() {
        let mut s = session_for(5, 9, "/tmp/a.md");
        s.id = "mv_0a1b2c".into();
        s.root = "/tmp".into();
        assert!(spoke_session_sane(&s));
        for bad in [
            MarkviewSession {
                id: "../x".into(),
                ..s.clone()
            },
            MarkviewSession {
                pid: 0,
                ..s.clone()
            },
            MarkviewSession {
                port: 0,
                ..s.clone()
            },
            MarkviewSession {
                root: "relative".into(),
                ..s.clone()
            },
            MarkviewSession {
                target: "x".repeat(5000),
                ..s.clone()
            },
        ] {
            assert!(!spoke_session_sane(&bad), "{bad:?}");
        }
    }
    fn lsof_available() -> bool {
        std::process::Command::new("lsof")
            .arg("-v")
            .output()
            .is_ok()
    }

    #[test]
    fn a_foreign_listener_is_a_port_conflict_and_a_free_port_is_not() {
        let held = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        let reason = port_conflict(port, None).expect("a held port conflicts");
        assert!(reason.contains("Read-only page"), "{reason}");
        // Only a fixture that shares loopback with the source host may ignore a PID.
        if lsof_available() {
            assert!(port_conflict(port, Some(std::process::id())).is_none());
        }
        assert!(port_conflict(port, Some(std::process::id() + 1)).is_some());
        drop(held);
        // A released ephemeral port is free only until some other socket takes it.
        // This once failed on Linux at the check below while passing alone and on
        // rerun. The cause was not reproduced; the likely one is a parallel test in
        // this binary (many bind or connect on ephemeral ports) being given the
        // number just released. A genuinely free port must read as free on one of a
        // few fresh ports; a check that always reports a conflict still fails.
        let mut ports = vec![port];
        let mut seen_free = port_conflict(port, None).is_none();
        while !seen_free && ports.len() < 10 {
            let next = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = next.local_addr().unwrap().port();
            drop(next);
            ports.push(port);
            seen_free = port_conflict(port, None).is_none();
        }
        assert!(seen_free, "no released port read as free: {ports:?}");
    }

    #[test]
    fn a_listener_is_proven_only_when_it_belongs_to_the_spawned_pid() {
        if !lsof_available() {
            eprintln!("SKIPPED: lsof is not available");
            return;
        }
        let held = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        assert_eq!(listener_proof(port, std::process::id(), None), Proof::Owned);
        assert_eq!(
            listener_proof(port, std::process::id() + 1, None),
            Proof::Foreign,
            "a foreign program holding the port is not the spawned ssh"
        );
        drop(held);
        assert_eq!(
            listener_proof(port, std::process::id(), None),
            Proof::Waiting
        );
        assert_eq!(
            listeners_with(Path::new("/nonexistent/lsof"), port),
            Listeners::Unknown
        );
    }

    #[test]
    fn review_output_is_private_and_an_existing_wider_file_is_tightened_and_emptied() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let fresh = dir.path().join("fresh.out");
        open_review_output(&fresh).unwrap();
        assert_eq!(mode(&fresh), 0o600);
        let old = dir.path().join("old.out");
        std::fs::write(&old, "stale verdict").unwrap();
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o644)).unwrap();
        open_review_output(&old).unwrap().write_all(b"new").unwrap();
        assert_eq!(mode(&old), 0o600);
        assert_eq!(std::fs::read(&old).unwrap(), b"new");
    }
}
