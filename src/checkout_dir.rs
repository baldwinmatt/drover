//! Creating a project checkout directory on the host it belongs to.

use crate::herdr::HerdrError;
use anyhow::{bail, ensure, Context, Result};
use std::{path::Path, time::Duration};

const GIT_INIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether `path` can be a checkout: absolute, so that it never resolves against
/// a daemon's own working directory, and within the path limit.
pub fn is_checkout_path(path: &str) -> bool {
    path.len() <= crate::MAX_PATH_BYTES && Path::new(path).is_absolute()
}

/// Create `path` and any missing parents, then optionally `git init` it.
/// An existing directory is accepted, so a retry is harmless; anything else
/// already at `path` is refused.
pub async fn create(path: &str, git_init: bool) -> Result<(), HerdrError> {
    create_and_init(path, git_init)
        .await
        .map_err(|e| HerdrError::new("unavailable", format!("{e:#}")))
}

async fn create_and_init(path: &str, git_init: bool) -> Result<()> {
    ensure!(is_checkout_path(path), "provide an absolute path");
    let directory = path.to_owned();
    crate::filesystem_probe(move || {
        std::fs::create_dir_all(&directory).with_context(|| format!("creating {directory}"))
    })
    .await?;
    if !git_init {
        return Ok(());
    }
    let output = tokio::time::timeout(
        GIT_INIT_TIMEOUT,
        tokio::process::Command::new("git")
            .args(["init", "--quiet", "--"])
            .arg(path)
            // Inherited repository overrides would initialize somewhere else.
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("the folder was created, but git init timed out")?
    .context("the folder was created, but git could not be run")?;
    if !output.status.success() {
        bail!(
            "the folder was created, but git init failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn creates_parents_and_initializes_only_when_asked() {
        let root = tempfile::tempdir().unwrap();
        let plain = root.path().join("a/b");
        create(plain.to_str().unwrap(), false).await.unwrap();
        assert!(plain.is_dir() && !plain.join(".git").exists());
        create(plain.to_str().unwrap(), true).await.unwrap();
        assert!(plain.join(".git").is_dir());
    }

    #[tokio::test]
    async fn refuses_a_relative_path_and_an_existing_file() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(create("relative/path", false).await.is_err());
        assert!(create(file.to_str().unwrap(), false).await.is_err());
    }
}
