//! Artifact identity, attachment history and owner attention, independent of providers.
use crate::state::{now_ms, StateData, Store};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use url::Url;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArtifactReference {
    Url { url: String },
    File { host: String, path: String },
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArtifactIdentity {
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
            Self::File { .. } => None,
        }
    }
    /// A public reference for the ledger: never query strings or credentials.
    pub fn ledger_reference(&self) -> String {
        match self {
            Self::File { host, path } => format!("{host}:{path}"),
            _ => {
                let mut url = Url::parse(&self.link().unwrap()).unwrap();
                url.set_query(None);
                url.set_fragment(None);
                url.to_string()
            }
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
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
    pub id: String,
    pub identity: ArtifactIdentity,
    pub group: ArtifactGroup,
    pub title: String,
    pub access: String,
    pub source_runs: BTreeSet<String>,
    pub github: Option<crate::github::PullObservation>,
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
    Ok(resolved)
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
            if url.host_str() == Some("github.com") {
                let p: Vec<_> = url.path().trim_matches('/').split('/').collect();
                if p.len() >= 4 && p[2] == "pull" {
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
                path = resolved_local_path(&path)?;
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
impl Store {
    pub fn artifact_transaction<T>(
        &mut self,
        action: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let previous = self.data.artifact_data.clone();
        let previous_pushes = self.data.push_reports.clone();
        let result = action(self).and_then(|value| {
            self.save()?;
            Ok(value)
        });
        if result.is_err() {
            self.data.artifact_data = previous;
            self.data.push_reports = previous_pushes;
        }
        result
    }
    pub(crate) fn ensure_artifact(
        &mut self,
        reference: ArtifactReference,
        group: Option<ArtifactGroup>,
        title: &str,
    ) -> Result<String> {
        let (identity, group, access) = identify(reference, group)?;
        if let Some(a) = self
            .data
            .artifact_data
            .artifacts
            .iter_mut()
            .find(|a| a.identity == identity)
        {
            if matches!(identity, ArtifactIdentity::File { .. }) {
                a.access = access;
            }
            return Ok(a.id.clone());
        }
        let title = if title.trim().is_empty() {
            identity.ledger_reference()
        } else {
            clean(title, 300, "artifact title")?
        };
        let id = format!("artifact_{}", crate::random_hex(6));
        self.data.artifact_data.artifacts.push(Artifact {
            id: id.clone(),
            identity,
            group,
            title,
            access,
            source_runs: Default::default(),
            github: None,
        });
        Ok(id)
    }
    pub(crate) fn attach_record(
        &mut self,
        artifact_id: &str,
        scope: AttachmentScope,
        actor: &str,
    ) -> Result<()> {
        scope.attribution(&self.data)?;
        anyhow::ensure!(
            self.data
                .artifact_data
                .artifacts
                .iter()
                .any(|a| a.id == artifact_id),
            "unknown artifact"
        );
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
        self.artifact_transaction(|s| {
            let id = match (reference, artifact_id) {
                (Some(reference), None) => s.ensure_artifact(reference, group, title)?,
                (None, Some(id)) => id,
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
                    || (!a.active && expected_revision.checked_add(1) == Some(a.revision)),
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
        let report_id = clean(report_id, 200, "report ID")?;
        let report_title = if title.trim().is_empty() {
            String::new()
        } else {
            clean(title, 300, "artifact title")?
        };
        let (report_identity, report_group, _) = identify(reference.clone(), group)?;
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
            let scope = AttachmentScope::Workstream(run.workstream_id.clone());
            let (project_id, workstream_id) = scope.attribution(&s.data)?;
            if let Some(report) = s
                .data
                .artifact_data
                .reports
                .iter()
                .find(|r| r.id == report_id && r.run_id == run_id)
            {
                let artifact = s
                    .data
                    .artifact_data
                    .artifacts
                    .iter()
                    .find(|a| a.id == report.artifact_id)
                    .unwrap();
                anyhow::ensure!(
                    artifact.identity == report_identity
                        && report.handoff == handoff
                        && report.title == report_title
                        && report.group == report_group,
                    "report ID already belongs to another report"
                );
                return Ok(artifact.clone());
            }
            let id = s.ensure_artifact(reference, group, title)?;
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
            artifact.source_runs.insert(run_id.into());
            let artifact = artifact.clone();
            s.attach_record(&id, scope, &format!("run:{run_id}"))?;
            s.data.artifact_data.reports.push(ArtifactReport {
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
        if self.data.artifact_data.attention.iter().any(|a| {
            a.artifact_id == artifact_id
                && a.source_key == source_key
                && a.kind == kind
                && a.project_id == project_id
        }) {
            return;
        }
        self.data.artifact_data.attention.push(ArtifactAttention {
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
        std::fs::remove_dir(tmp).unwrap();
        s.create_project("Later").unwrap();
        let s = Store::open(dir.path().join("state.json")).unwrap();
        assert!(s.data.artifact_data.artifacts.is_empty());
    }
}
