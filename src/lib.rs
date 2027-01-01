//! Drover hub: durable state, a Herdr observer, a Unix-socket daemon and a
//! loopback HTTP service that talks to the daemon over that socket.

pub mod artifacts;
pub mod auto_close;
pub mod browser_login;
pub mod build_commander;
pub mod checkout_dir;
pub mod continuation;
pub mod daemon;
pub mod deletion;
pub(crate) mod durable;
pub mod github;
pub mod herdr;
pub mod history;
pub mod host;
pub mod http;
pub mod ledger;
pub mod lifecycle;
pub mod log;
pub mod mcp;
pub mod messages;
pub mod migrate;
pub mod outcomes;
pub mod paths;
pub mod provenance;
pub mod registry;
pub mod spoke;
pub mod state;
pub mod ticket_gates;
pub mod verify;
pub mod waits;
pub mod work;
pub mod workflow;

/// Random lowercase-hex string of `bytes` random bytes.
pub fn random_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut buf = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    hex(&buf)
}

/// Byte limit for a path or argument crossing the hub/spoke boundary.
pub const MAX_PATH_BYTES: usize = 4096;
/// Argument-count limit for a remote authentication selection.
pub const MAX_ARGUMENTS: usize = 32;
/// Checkout-count limit for diagnostics and their hub/spoke validation.
pub const MAX_CHECKOUTS: usize = 32;

/// Lowercase hexadecimal encoding of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Lowercase-hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

/// Lowercase-hex SHA-256 of the JSON serialization of `value`.
pub fn json_sha256_hex(value: &impl serde::Serialize) -> serde_json::Result<String> {
    Ok(sha256_hex(&serde_json::to_vec(value)?))
}

/// Write an executable test script that can be exec'd at once. Another
/// test's `fork` can copy our write descriptor and hold it until its own
/// `exec`, and Linux refuses to exec a script someone still has open for
/// writing (ETXTBSY). Probe with a side-effect-free run, bounded, until
/// no such copy remains.
#[cfg(test)]
pub(crate) fn write_script(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let body = body.replacen(
        "#!/bin/sh\n",
        "#!/bin/sh\n[ -n \"$DROVER_SCRIPT_PROBE\" ] && exit 0\n",
        1,
    );
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match std::process::Command::new(path)
            .env("DROVER_SCRIPT_PROBE", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        {
            Ok(_) => return,
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(error) => panic!("test script {} cannot run: {error}", path.display()),
        }
    }
}

#[cfg(test)]
mod hash_tests {
    #[test]
    fn hex_helpers_match_golden_values() {
        assert_eq!(super::hex(&[0, 15, 16, 255]), "000f10ff");
        assert_eq!(
            super::sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            super::json_sha256_hex(&serde_json::json!({"a": 1})).unwrap(),
            super::sha256_hex(br#"{"a":1}"#)
        );
    }
}

pub mod remote_mcp;

pub mod planning;

pub mod doctor;
pub mod recovery;
pub mod run_list;

/// Errors meaning only that this filesystem or descriptor cannot fsync a
/// directory. Anything else (EIO, ENOSPC, EDQUOT, ...) is a real failure.
pub(crate) fn directory_sync_unsupported(error: &std::io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        [
            libc::EINVAL,
            libc::ENOTSUP,
            libc::EOPNOTSUPP,
            libc::ENOSYS,
            libc::EBADF,
        ]
        .contains(&code)
    })
}

#[cfg(test)]
thread_local! {
    static DIRECTORY_SYNC_FAULT: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
    static DIRECTORY_SYNC_FAULT_ONCE: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
}
/// Makes this thread's directory syncs fail with `errno` until dropped.
#[cfg(test)]
pub(crate) struct DirectorySyncFault;
#[cfg(test)]
impl DirectorySyncFault {
    pub(crate) fn inject(errno: i32) -> Self {
        DIRECTORY_SYNC_FAULT.with(|fault| fault.set(Some(errno)));
        Self
    }

    /// Fails only the first directory sync on this thread with `errno`, then
    /// clears itself, so a later sync (such as a restore) succeeds.
    pub(crate) fn inject_first(errno: i32) -> Self {
        DIRECTORY_SYNC_FAULT_ONCE.with(|fault| fault.set(Some(errno)));
        Self
    }
}
#[cfg(test)]
impl Drop for DirectorySyncFault {
    fn drop(&mut self) {
        DIRECTORY_SYNC_FAULT.with(|fault| fault.set(None));
        DIRECTORY_SYNC_FAULT_ONCE.with(|fault| fault.set(None));
    }
}

/// The one parent-directory sync used after every tmp+rename or create. It
/// tolerates only "directory fsync unsupported" errors; a real I/O error is
/// returned for the caller to roll back, or to report that the change landed.
/// Rule: the landing policy belongs to the caller of `durable::replace`.
/// state.json and remote MCP state: rename landed, keep and warn. Settings and
/// the service record restore the old file so disk and memory agree. The spoke
/// journal returns the error with the new file on disk and keeps the in-flight
/// entry in memory, so a replay answers `ambiguous`. The browser login
/// locator reports `ChangeLanded`.
pub(crate) fn sync_parent(path: &std::path::Path) -> anyhow::Result<()> {
    let directory = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let synced = (|| -> std::io::Result<()> {
        #[cfg(test)]
        if let Some(code) = DIRECTORY_SYNC_FAULT_ONCE.with(|fault| fault.take()) {
            return Err(std::io::Error::from_raw_os_error(code));
        }
        #[cfg(test)]
        if let Some(code) = DIRECTORY_SYNC_FAULT.with(|fault| fault.get()) {
            return Err(std::io::Error::from_raw_os_error(code));
        }
        std::fs::File::open(directory)?.sync_all()
    })();
    match synced {
        Err(error) if !directory_sync_unsupported(&error) => Err(error.into()),
        _ => Ok(()),
    }
}

/// For changes that cannot be undone after their rename or removal: a failed
/// directory sync must say the change landed, never that it did not happen.
#[derive(Debug)]
pub struct ChangeLanded {
    pub path: std::path::PathBuf,
    pub source: anyhow::Error,
}
impl std::fmt::Display for ChangeLanded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "The change to {} landed, but its directory could not be synced ({:#}); it may not survive a power loss. Inspect the file before retrying; nothing was rolled back",
            self.path.display(),
            self.source
        )
    }
}
impl std::error::Error for ChangeLanded {}
/// `sync_parent` for an already committed, non-rollbackable change.
pub(crate) fn sync_landed_parent(path: &std::path::Path) -> anyhow::Result<()> {
    sync_parent(path).map_err(|source| {
        ChangeLanded {
            path: path.into(),
            source,
        }
        .into()
    })
}

/// A transient connection or descriptor shortage must not stop the Unix server.
pub(crate) async fn accept_unix(
    listener: &tokio::net::UnixListener,
) -> (tokio::net::UnixStream, tokio::net::unix::SocketAddr) {
    loop {
        match listener.accept().await {
            Ok(connection) => return connection,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(error) => {
                eprintln!("Unix socket accept failed: {error}; retrying after resources recover");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
    }
}

/// Blocking filesystem workers that have started and not yet returned. A
/// timed-out walk on a hung mount cannot be cancelled, so it keeps its permit
/// until the kernel lets it go; once this many are stuck, new probes are
/// refused instead of queueing behind them in the shared blocking pool.
pub(crate) static FILESYSTEM_WORKERS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
pub(crate) const MAX_FILESYSTEM_WORKERS: usize = 16;

struct FilesystemWorker(&'static std::sync::atomic::AtomicUsize);

impl FilesystemWorker {
    fn admit(counter: &'static std::sync::atomic::AtomicUsize, max: usize) -> anyhow::Result<Self> {
        use std::sync::atomic::Ordering::SeqCst;
        counter
            .fetch_update(SeqCst, SeqCst, |n| (n < max).then_some(n + 1))
            .map(|_| Self(counter))
            .map_err(|_| {
                anyhow::anyhow!(
                    "too many filesystem checks are still running; a mount may be unresponsive"
                )
            })
    }
}

impl Drop for FilesystemWorker {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Run a filesystem check on the blocking pool for at most `limit`, under the
/// shared stuck-worker cap. The permit moves into the worker, so a timed-out
/// check that is still blocked in the kernel stays counted.
pub(crate) async fn bounded_filesystem<T: Send + 'static>(
    limit: std::time::Duration,
    probe: impl FnOnce() -> T + Send + 'static,
) -> anyhow::Result<T> {
    bounded_filesystem_in(&FILESYSTEM_WORKERS, MAX_FILESYSTEM_WORKERS, limit, probe).await
}

/// A filesystem check outlived its limit. Typed so callers match on the error,
/// not on its wording.
#[derive(Debug)]
pub(crate) struct FilesystemTimedOut;

impl std::fmt::Display for FilesystemTimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("filesystem check timed out")
    }
}

impl std::error::Error for FilesystemTimedOut {}

pub(crate) async fn bounded_filesystem_in<T: Send + 'static>(
    counter: &'static std::sync::atomic::AtomicUsize,
    max: usize,
    limit: std::time::Duration,
    probe: impl FnOnce() -> T + Send + 'static,
) -> anyhow::Result<T> {
    let permit = FilesystemWorker::admit(counter, max)?;
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        probe()
    });
    match tokio::time::timeout(limit, worker).await {
        Ok(result) => result.map_err(|e| anyhow::anyhow!("filesystem worker failed: {e}")),
        Err(_) => Err(FilesystemTimedOut.into()),
    }
}

/// Bound filesystem probes without occupying an async worker on a hung mount.
pub(crate) async fn filesystem_probe<T: Send + 'static>(
    probe: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    filesystem_probe_within(std::time::Duration::from_secs(5), probe).await
}

async fn filesystem_probe_within<T: Send + 'static>(
    limit: std::time::Duration,
    probe: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    bounded_filesystem(limit, probe).await.map_err(|e| {
        if e.downcast_ref::<FilesystemTimedOut>().is_some() {
            anyhow::anyhow!("filesystem probe timed out")
        } else {
            e
        }
    })?
}

#[cfg(test)]
mod filesystem_worker_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    static TEST_WORKERS: AtomicUsize = AtomicUsize::new(0);

    #[tokio::test]
    async fn a_probe_timeout_is_a_typed_error_that_filesystem_probe_rewrites() {
        // F4 #11: callers match the type, so rewording the text cannot break them.
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let held = gate.clone();
        let hold = move || {
            let (open, signal) = &*held;
            let mut open = open.lock().unwrap();
            while !*open {
                open = signal.wait(open).unwrap();
            }
        };
        let error = bounded_filesystem(Duration::from_millis(20), hold.clone())
            .await
            .unwrap_err();
        assert!(
            error.downcast_ref::<FilesystemTimedOut>().is_some(),
            "{error}"
        );
        let rewritten = filesystem_probe_within(Duration::from_millis(20), move || {
            hold();
            Ok(())
        })
        .await
        .unwrap_err();
        assert_eq!(rewritten.to_string(), "filesystem probe timed out");
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }

    #[tokio::test]
    async fn stuck_filesystem_checks_are_capped_instead_of_exhausting_the_blocking_pool() {
        // F2b #10: abandoned walks keep their permit until they return.
        const CAP: usize = 4;
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let hold = |gate: Arc<(Mutex<bool>, Condvar)>| {
            move || {
                let (open, signal) = &*gate;
                let mut open = open.lock().unwrap();
                while !*open {
                    open = signal.wait(open).unwrap();
                }
            }
        };
        for _ in 0..CAP {
            let error = bounded_filesystem_in(
                &TEST_WORKERS,
                CAP,
                Duration::from_millis(20),
                hold(gate.clone()),
            )
            .await
            .unwrap_err();
            assert!(error.to_string().contains("timed out"), "{error}");
        }
        let error = bounded_filesystem_in(&TEST_WORKERS, CAP, Duration::from_secs(1), || ())
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("too many filesystem checks"),
            "{error}"
        );
        // Letting the stuck workers go frees their permits.
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        for _ in 0..500 {
            if bounded_filesystem_in(&TEST_WORKERS, CAP, Duration::from_secs(1), || ())
                .await
                .is_ok()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("permits were never returned");
    }
}
pub mod run_controls;
pub mod settings;

pub mod process_identity;
pub mod service;
pub mod startup;

pub mod cli_auth;

pub mod cli_launch;
pub mod cli_read;

#[cfg(test)]
mod directory_sync_tests {
    use super::*;

    #[test]
    fn only_unsupported_directory_sync_errors_are_tolerated() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        for errno in [
            libc::EINVAL,
            libc::ENOTSUP,
            libc::EOPNOTSUPP,
            libc::ENOSYS,
            libc::EBADF,
        ] {
            let _fault = DirectorySyncFault::inject(errno);
            sync_parent(&file).unwrap_or_else(|e| panic!("errno {errno} must be tolerated: {e}"));
        }
        for errno in [libc::EIO, libc::ENOSPC, libc::EDQUOT, libc::EACCES] {
            let _fault = DirectorySyncFault::inject(errno);
            let error = sync_parent(&file).expect_err("a real I/O error must propagate");
            assert_eq!(
                error
                    .downcast_ref::<std::io::Error>()
                    .and_then(|e| e.raw_os_error()),
                Some(errno)
            );
        }
        sync_parent(&file).unwrap();
    }

    #[test]
    fn a_landed_change_error_says_the_change_is_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let _fault = DirectorySyncFault::inject(libc::EIO);
        let error = sync_landed_parent(&dir.path().join("f")).unwrap_err();
        assert!(error.downcast_ref::<ChangeLanded>().is_some());
        let message = format!("{error:#}");
        assert!(message.contains("landed") && message.contains("nothing was rolled back"));
    }
}
