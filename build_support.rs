//! Source provenance captured only by the build script, never by the running hub.
use std::path::Path;
use std::process::Command;

#[derive(Debug, PartialEq, Eq)]
pub struct SourceIdentity {
    pub commit: String,
    pub dirty: bool,
}

fn git(source: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    // A caller's Git context must not replace the binary's source checkout.
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    let output = command
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(source)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(())?;
    String::from_utf8(output.stdout).ok()
}

pub fn source_identity(source: &Path) -> Option<SourceIdentity> {
    // Both a normal .git directory and a worktree's .git file are valid. An
    // archive nested in an unrelated checkout must never inherit its identity.
    if !source.join(".git").exists() {
        return None;
    }
    let root = git(source, &["rev-parse", "--show-toplevel"])?;
    if Path::new(root.trim()).canonicalize().ok()? != source.canonicalize().ok()? {
        return None;
    }
    let commit = git(source, &["rev-parse", "--verify", "HEAD"])?;
    let commit = commit.trim();
    if commit.len() < 7 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let status = git(
        source,
        &[
            "status",
            "--porcelain",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ],
    )?;
    Some(SourceIdentity {
        commit: commit.to_owned(),
        dirty: !status.is_empty(),
    })
}
