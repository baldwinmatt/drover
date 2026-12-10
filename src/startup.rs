//! Selected-state startup coordination. Locks outlive startup and settings are
//! read only after the hub owns its directory. No port probing implies trust.
use anyhow::{bail, Context, Result};
use std::{
    fs::File,
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub fn directory(dir: &Path) -> Result<PathBuf> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let metadata = std::fs::metadata(dir)?;
    // SAFETY: geteuid reads the current effective user ID.
    let uid = unsafe { libc::geteuid() };
    anyhow::ensure!(
        metadata.uid() == uid && metadata.mode() & 0o022 == 0,
        "state directory must be owned by the current user and writable only by its owner: {}",
        dir.display()
    );
    Ok(std::fs::canonicalize(dir)?)
}
/// Which step of taking an exclusive lock file failed.
pub(crate) enum LockFailure {
    Open(std::io::Error),
    Lock(std::io::Error),
}

#[cfg(test)]
thread_local! {
    static FLOCK_FAULT: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
}
/// Makes this thread's `lock_file` calls fail at `flock` with `errno` until
/// dropped, as a filesystem without flock support does.
#[cfg(test)]
pub(crate) struct FlockFault;
#[cfg(test)]
impl FlockFault {
    pub(crate) fn inject(errno: i32) -> Self {
        FLOCK_FAULT.with(|fault| fault.set(Some(errno)));
        Self
    }
}
#[cfg(test)]
impl Drop for FlockFault {
    fn drop(&mut self) {
        FLOCK_FAULT.with(|fault| fault.set(None));
    }
}

/// Open (creating, mode 0600, never following a final link) and exclusively
/// `flock` a lock file without blocking. `Ok(None)` means another holder has it.
pub(crate) fn lock_file(path: &Path) -> std::result::Result<Option<File>, LockFailure> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(LockFailure::Open)?;
    // A test fault returns early; the real flock below is the same
    // unconditional code in test and production builds.
    #[cfg(test)]
    if let Some(code) = FLOCK_FAULT.with(|fault| fault.get()) {
        return lock_refusal(std::io::Error::from_raw_os_error(code));
    }
    // SAFETY: flock operates on the descriptor held by `file`.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    lock_refusal(std::io::Error::last_os_error())
}

/// A failed `flock`: another holder is `Ok(None)`, anything else a failure.
fn lock_refusal(error: std::io::Error) -> std::result::Result<Option<File>, LockFailure> {
    if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(LockFailure::Lock(error))
    }
}
fn try_lock(dir: &Path, name: &str) -> Result<Option<File>> {
    match lock_file(&dir.join(name)) {
        Ok(lock) => Ok(lock),
        Err(LockFailure::Open(error) | LockFailure::Lock(error)) => Err(error.into()),
    }
}
pub fn lock_hub(dir: &Path) -> Result<File> {
    crate::daemon::lock_state_directory(dir, crate::state::HUB_LOCK, "hub daemon")
}

/// Serializes selected-state startup and native service ownership changes.
pub async fn lock_operation(dir: &Path) -> Result<File> {
    for _ in 0..300 {
        if let Some(lock) = try_lock(dir, crate::state::OPEN_LOCK)? {
            return Ok(lock);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("another selected-state startup/service operation is still in progress; retry shortly")
}

pub async fn open(layout: &crate::paths::Layout) -> Result<String> {
    let mut layout = layout.clone();
    layout.state = directory(&layout.state)?;
    let dir = layout.state.clone();
    let _open_lock = lock_operation(&dir).await?;
    if let Some(url) = crate::service::open_installed(&layout).await? {
        return Ok(url);
    }
    if let Ok(url) = crate::browser_login::mint(&dir).await {
        return Ok(url);
    }
    let mut child = if let Some(lock) = try_lock(&dir, crate::state::HUB_LOCK)? {
        // Release before the child claims it. A racing foreground hub is safe:
        // only one hub can own state; discovery still uses selected-state auth.
        drop(lock);
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dir.join("hub-startup.log"))?;
        let mut command = Command::new(std::env::current_exe()?);
        command.arg("hub");
        if let Some(flag) = layout.state_dir_flag() {
            command.arg("--state-dir").arg(flag);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log);
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and touches no Rust state between
        // fork and exec. The background hub must survive the opening terminal.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Some(command.spawn().context("starting selected hub")?)
    } else {
        None
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < deadline {
        if let Ok(url) = crate::browser_login::mint(&dir).await {
            return Ok(url);
        }
        if let Some(process) = child.as_mut() {
            if let Some(status) = process.try_wait()? {
                // A separately started hub may have won the state lock.
                if let Ok(url) = crate::browser_login::mint(&dir).await {
                    return Ok(url);
                }
                if try_lock(&dir, crate::state::HUB_LOCK)?.is_none() {
                    // The winner may still be binding its listeners. Keep the
                    // startup deadline instead of failing a valid race.
                    child = None;
                } else {
                    bail!("selected hub failed to start ({status}); inspect {}. An occupied listen port must be freed or changed in this directory's settings", dir.join("hub-startup.log").display());
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("selected hub did not expose authenticated local login; inspect {}. If this hub predates drover open, restart it explicitly. No other hub or occupied port was used", dir.join("hub-startup.log").display())
}

pub fn headless() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some()
        || std::env::var_os("SSH_CLIENT").is_some()
        || std::env::var_os("SSH_TTY").is_some()
        || (cfg!(target_os = "linux")
            && std::env::var_os("DISPLAY").is_none()
            && std::env::var_os("WAYLAND_DISPLAY").is_none())
}
pub fn browser(url: &str) -> Result<()> {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let status = Command::new(program)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        bail!("browser launcher exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn try_lock_is_exclusive_and_refuses_a_planted_link() {
        let dir = tempfile::tempdir().unwrap();
        let first = try_lock(dir.path(), "a.lock").unwrap().unwrap();
        assert!(try_lock(dir.path(), "a.lock").unwrap().is_none());
        drop(first);
        assert!(try_lock(dir.path(), "a.lock").unwrap().is_some());
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), dir.path().join("b.lock"))
            .unwrap();
        assert!(try_lock(dir.path(), "b.lock").is_err());
    }

    #[test]
    fn try_lock_creates_the_lock_file_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let _held = try_lock(dir.path(), "a.lock").unwrap().unwrap();
        let mode = std::fs::metadata(dir.path().join("a.lock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
    }

    #[test]
    fn a_flock_failure_other_than_contention_is_an_error_not_a_held_lock() {
        let dir = tempfile::tempdir().unwrap();
        {
            let _fault = FlockFault::inject(libc::EWOULDBLOCK);
            assert!(try_lock(dir.path(), "a.lock").unwrap().is_none());
        }
        let _fault = FlockFault::inject(libc::ENOLCK);
        let error = try_lock(dir.path(), "a.lock").unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .and_then(|e| e.raw_os_error()),
            Some(libc::ENOLCK),
            "{error:#}"
        );
    }
}
