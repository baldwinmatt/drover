//! Drover hub: durable state, a Herdr observer, a Unix-socket daemon and a
//! loopback HTTP service that talks to the daemon over that socket.

pub mod artifacts;
pub mod daemon;
pub mod github;
pub mod herdr;
pub mod history;
pub mod host;
pub mod http;
pub mod ledger;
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
    buf.iter().map(|b| format!("{b:02x}")).collect()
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

/// Bound filesystem probes without occupying an async worker on a hung mount.
pub(crate) async fn filesystem_probe<T: Send + 'static>(
    probe: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::task::spawn_blocking(probe),
    )
    .await
    .map_err(|_| anyhow::anyhow!("filesystem probe timed out"))??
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
