//! Drover hub: durable state, a Herdr observer, a Unix-socket daemon and a
//! loopback HTTP service that talks to the daemon over that socket.

pub mod artifacts;
pub mod auto_close;
pub mod browser_login;
pub mod continuation;
pub mod daemon;
pub mod deletion;
pub mod github;
pub mod herdr;
pub mod history;
pub mod host;
pub mod http;
pub mod ledger;
pub mod lifecycle;
pub mod mcp;
pub mod provenance;
pub mod spoke;
pub mod state;
pub mod verify;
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

/// Make a renamed or newly created directory entry durable.
pub(crate) fn sync_parent(path: &std::path::Path) -> anyhow::Result<()> {
    std::fs::File::open(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new(".")),
    )?
    .sync_all()?;
    Ok(())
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

/// Rename has committed: a parent-sync failure cannot roll back that file.
/// Retry transient errors, and tolerate filesystems without directory fsync.
pub(crate) fn sync_committed_parent(path: &std::path::Path) {
    for attempt in 0..2 {
        match sync_parent(path) {
            Ok(()) => return,
            Err(error) => {
                if error
                    .downcast_ref::<std::io::Error>()
                    .and_then(|e| e.raw_os_error())
                    .is_some_and(|code| [libc::EINVAL, libc::ENOTSUP, libc::EBADF].contains(&code))
                {
                    return;
                }
                eprintln!(
                    "committed {} but parent directory sync failed (attempt {}): {error:#}",
                    path.display(),
                    attempt + 1
                );
            }
        }
    }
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
