#[path = "../build_support.rs"]
mod build_support;

use build_support::source_identity;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let result = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn repository(dir: &Path) {
    git(dir, &["init", "--quiet"]);
    git(dir, &["config", "user.name", "Build identity test"]);
    git(dir, &["config", "user.email", "build@example.invalid"]);
    std::fs::write(dir.join("source"), "original").unwrap();
    git(dir, &["add", "source"]);
    git(dir, &["commit", "--quiet", "-m", "source"]);
}

#[test]
fn records_clean_dirty_and_untracked_source_at_build_time() {
    let temp = tempfile::tempdir().unwrap();
    repository(temp.path());
    let clean = source_identity(temp.path()).unwrap();
    assert!(!clean.dirty);
    std::fs::write(temp.path().join("source"), "changed").unwrap();
    let dirty = source_identity(temp.path()).unwrap();
    assert!(dirty.dirty);
    assert_eq!(dirty.commit, clean.commit);
    // The captured value is a snapshot, not a view of the current checkout.
    assert!(!clean.dirty);
    git(temp.path(), &["checkout", "--", "source"]);
    std::fs::write(temp.path().join("untracked"), "new").unwrap();
    assert!(source_identity(temp.path()).unwrap().dirty);
}

#[test]
fn accepts_worktree_git_files_and_tracks_new_commits() {
    let temp = tempfile::tempdir().unwrap();
    repository(temp.path());
    let worktree = tempfile::tempdir().unwrap();
    git(
        temp.path(),
        &[
            "worktree",
            "add",
            "--detach",
            worktree.path().to_str().unwrap(),
        ],
    );
    assert!(worktree.path().join(".git").is_file());
    let original = source_identity(worktree.path()).unwrap();
    assert!(!original.dirty);
    std::fs::write(worktree.path().join("source"), "changed").unwrap();
    git(worktree.path(), &["commit", "--quiet", "-am", "changed"]);
    let updated = source_identity(worktree.path()).unwrap();
    assert!(!updated.dirty);
    assert_ne!(original.commit, updated.commit);
}

#[test]
fn archives_unborn_and_broken_git_metadata_are_unknown() {
    let temp = tempfile::tempdir().unwrap();
    assert!(source_identity(temp.path()).is_none());
    git(temp.path(), &["init", "--quiet"]);
    assert!(source_identity(temp.path()).is_none());
    repository(temp.path());
    let archive = temp.path().join("archive");
    std::fs::create_dir(&archive).unwrap();
    assert!(source_identity(&archive).is_none());
    std::fs::write(
        archive.join(".git"),
        "gitdir: /nonexistent/drover-build-test",
    )
    .unwrap();
    assert!(source_identity(&archive).is_none());
}

#[test]
fn caller_git_environment_cannot_replace_build_source() {
    let source = tempfile::tempdir().unwrap();
    repository(source.path());
    let other = tempfile::tempdir().unwrap();
    repository(other.path());
    std::fs::write(other.path().join("source"), "unrelated dirty checkout").unwrap();
    let expected = source_identity(source.path()).unwrap();
    // Use a child process so parallel tests never observe modified environment.
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "git_environment_override_child", "--ignored"])
        .env("BUILD_TEST_SOURCE", source.path())
        .env("BUILD_TEST_COMMIT", expected.commit)
        .env("GIT_DIR", other.path().join(".git"))
        .env("GIT_WORK_TREE", other.path())
        .env("GIT_INDEX_FILE", other.path().join(".git/index"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore = "invoked by the Git environment isolation test in a subprocess"]
fn git_environment_override_child() {
    let source = std::env::var("BUILD_TEST_SOURCE").unwrap();
    let identity = source_identity(Path::new(&source)).unwrap();
    assert_eq!(identity.commit, std::env::var("BUILD_TEST_COMMIT").unwrap());
    assert!(!identity.dirty);
}
