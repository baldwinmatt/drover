use super::{Hub, Request, Response};
use anyhow::{Context, Result};
use serde::Serialize;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

#[cfg(test)]
mod tests;

/// Longest accepted request line, in bytes, including the newline.
const MAX_LINE: u64 = 1 << 20;

fn oversized_line() -> Response {
    Response::Err {
        ok: false,
        error: format!("request line exceeds {MAX_LINE} bytes"),
    }
}

async fn reply(w: &mut tokio::net::unix::OwnedWriteHalf, resp: &Response) -> Result<()> {
    let mut out = serde_json::to_vec(resp)?;
    out.push(b'\n');
    w.write_all(&out).await?;
    Ok(())
}

/// Pipelined requests stay buffered until the current request completes.
async fn hung_up(r: &mut BufReader<tokio::net::unix::OwnedReadHalf>) {
    match r.fill_buf().await {
        Ok([]) => {
            // A held-open request still needs cancellation on full disconnect.
            // A zero-byte write distinguishes that from closing only the
            // request side, without adding bytes to the reply.
            let stream = r.get_ref().as_ref();
            loop {
                if stream.writable().await.is_err() {
                    return;
                }
                match stream.try_write(&[]) {
                    Err(error) if error.kind() != std::io::ErrorKind::WouldBlock => return,
                    _ => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        }
        Err(_) => {}
        Ok(_) => std::future::pending::<()>().await,
    }
}

/// The process and user on the other end of a connection, refused unless it
/// runs as the hub's own user.
fn own_user_peer(peer: Option<&tokio::net::unix::UCred>) -> Result<(u32, u32)> {
    peer.and_then(|p| Some((u32::try_from(p.pid()?).ok()?, p.uid())))
        .filter(|&(pid, uid)| pid > 0 && uid == unsafe { libc::geteuid() })
        .context("Native peer process identity unavailable")
}

pub(super) async fn serve_conn(hub: Arc<Hub>, stream: UnixStream) -> Result<()> {
    let peer = stream.peer_cred().ok();
    let (r, mut w) = stream.into_split();
    let mut r = BufReader::new(r);
    let mut buf = Vec::new();
    loop {
        // The limit applies to each line, not to the connection as a whole.
        buf.clear();
        let n = (&mut r)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut buf)
            .await?;
        if n == 0 {
            return Ok(());
        }
        if buf.len() as u64 > MAX_LINE {
            reply(&mut w, &oversized_line()).await?;
            return Ok(());
        }
        let resp = match serde_json::from_slice::<Request>(&buf) {
            // A client that hangs up mid-request (a cancelled agent call) must
            // not leave its handler waiting, or consume an answer unseen.
            Ok(Request::ObserveMcpClient { hello }) => {
                let result = match own_user_peer(peer.as_ref()) {
                    Ok((pid, uid)) => hub.observe_mcp_client(hello, pid, uid).await,
                    Err(e) => Err(e),
                };
                match result {
                    Ok(()) => Response::Done { ok: true },
                    Err(e) => Response::Err {
                        ok: false,
                        error: e.to_string(),
                    },
                }
            }
            Ok(Request::ResolveStandingClient { hello }) => {
                let resolved = match own_user_peer(peer.as_ref()) {
                    Ok((pid, _)) => hub.resolve_standing_client(hello, pid).await,
                    Err(e) => Err(e),
                };
                match resolved {
                    Ok(run_id) => Response::StandingClient { ok: true, run_id },
                    Err(e) if e.is::<crate::mcp::ReconnectRequired>() => {
                        Response::ReconnectRequired {
                            ok: false,
                            reconnect: true,
                            error: e.to_string(),
                        }
                    }
                    Err(e) => Response::Err {
                        ok: false,
                        error: e.to_string(),
                    },
                }
            }
            Ok(req @ (Request::WaitAnswer { .. } | Request::DecideTrust { .. })) => {
                tokio::select! {
                    resp = hub.handle(req) => resp,
                    () = hung_up(&mut r) => return Ok(()),
                }
            }
            Ok(req) => hub.handle(req).await,
            Err(e) => Response::Err {
                ok: false,
                error: format!("bad request: {e}"),
            },
        };
        reply(&mut w, &resp).await?;
    }
}

/// Prepare and lock a daemon state directory for its full lifetime.
pub fn lock_state_directory(dir: &Path, name: &str, role: &str) -> Result<std::fs::File> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {role} state directory {}", dir.display()))?;
    let metadata = std::fs::metadata(dir)
        .with_context(|| format!("checking {role} state directory {}", dir.display()))?;
    // SAFETY: geteuid reads the current process's effective user ID.
    let uid = unsafe { libc::geteuid() };
    anyhow::ensure!(
        metadata.uid() == uid && metadata.mode() & 0o022 == 0,
        "{role} state directory must be owned by the current user and writable only by its owner: {} (mode {:04o}, owner UID {}, current UID {uid}). If you own it, run chmod go-w -- <state-directory>",
        dir.display(),
        metadata.mode() & 0o7777,
        metadata.uid()
    );
    let path = dir.join(name);
    match crate::startup::lock_file(&path) {
        Ok(Some(file)) => Ok(file),
        Ok(None) => anyhow::bail!("a {role} is already using {}", dir.display()),
        Err(crate::startup::LockFailure::Open(error)) => Err(error)
            .with_context(|| format!("opening {role} state lock {}", path.display())),
        Err(crate::startup::LockFailure::Lock(error)) => Err(error).with_context(|| {
            format!(
                "locking {role} state directory {}: the state directory needs a filesystem with flock support (NFSv3 without a lock manager and some FUSE mounts lack it); use a local --state-dir (for a spoke, also pass --spoke-socket to the hub)",
                dir.display()
            )
        }),
    }
}

/// Leases written by earlier builds were `dev:ino:sec:nsec`; keep recognising
/// them by dropping the device number.
fn lease_identity(recorded: &str) -> String {
    let fields: Vec<&str> = recorded.trim().split(':').collect();
    if fields.len() == 4 {
        fields[1..].join(":")
    } else {
        recorded.trim().to_owned()
    }
}

/// A published listener and the lease that protects its pathname.
#[derive(Debug)]
pub struct BoundSocket {
    listener: UnixListener,
    _lease: std::fs::File,
}

impl std::ops::Deref for BoundSocket {
    type Target = UnixListener;

    fn deref(&self) -> &Self::Target {
        &self.listener
    }
}

pub fn bind(socket: &Path) -> Result<BoundSocket> {
    bind_role(socket, "hub daemon")
}

pub fn bind_spoke(socket: &Path) -> Result<BoundSocket> {
    bind_role(socket, "spoke")
}

fn bind_role(socket: &Path, role: &str) -> Result<BoundSocket> {
    use std::io::{Read, Seek, Write};

    let socket = canonical_socket_path(socket)?;
    let mut name = std::ffi::OsString::from(".drover-");
    name.push(socket.file_name().context("socket path needs a filename")?);
    name.push(".lock");
    let lease_path = socket.with_file_name(name);
    let mut lease = match crate::startup::lock_file(&lease_path) {
        Ok(Some(lease)) => lease,
        Ok(None) => anyhow::bail!("a {role} is already listening on {}", socket.display()),
        Err(crate::startup::LockFailure::Open(error)) => {
            return Err(error)
                .with_context(|| format!("opening socket lock {}", lease_path.display()))
        }
        Err(crate::startup::LockFailure::Lock(error)) => {
            return Err(error).with_context(|| {
                format!(
                    "locking socket {}: the socket directory needs a filesystem with flock support; use a local --state-dir or --socket (for a spoke, also pass --spoke-socket to the hub)",
                    socket.display()
                )
            })
        }
    };
    let mut previous = String::new();
    let _ = (&mut lease).take(256).read_to_string(&mut previous);
    let previous = lease_identity(&previous);
    // The identity is durable before the socket is published, so a kill at any
    // point leaves a lease that recognises the socket or no socket at all.
    let listener = bind_with(
        &socket,
        role,
        &previous,
        |identity| {
            lease.rewind()?;
            lease.set_len(0)?;
            lease.write_all(identity.as_bytes())?;
            lease.sync_data()?;
            Ok(())
        },
        || {},
    )?;
    Ok(BoundSocket {
        listener,
        _lease: lease,
    })
}

fn canonical_socket_path(socket: &Path) -> Result<std::path::PathBuf> {
    let validate_length = |socket: &Path| -> Result<()> {
        // sockaddr_un limits: 104 bytes on macOS, 108 on Linux (including NUL).
        if socket.as_os_str().len() >= 100 {
            anyhow::bail!(
                "socket path is too long for a Unix socket ({} bytes): {}\nUse a shorter --state-dir or pass --socket with a shorter path",
                socket.as_os_str().len(),
                socket.display()
            );
        }
        Ok(())
    };
    validate_length(socket)?;
    // MCP clients use the absolute canonical address, so validate and bind
    // that address before advertising a healthy hub or spoke.
    let parent = socket
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canonical = std::fs::canonicalize(parent)
        .with_context(|| format!("resolving socket directory {}", parent.display()))?
        .join(socket.file_name().context("socket path needs a filename")?);
    validate_length(&canonical)?;
    Ok(canonical)
}

/// Inode and modification time. Not ctime: chmod, chown and linking change it,
/// and the staged socket is hard-linked into place after recording. Not the
/// device number either: a remount or re-attached volume renumbers it, and the
/// lease file beside the socket already scopes the identity to one directory.
fn socket_identity(metadata: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!(
        "{}:{}:{}",
        metadata.ino(),
        metadata.mtime(),
        metadata.mtime_nsec()
    )
}

fn bind_with(
    socket: &Path,
    role: &str,
    previous_identity: &str,
    record_identity: impl FnOnce(&str) -> Result<()>,
    before_publish: impl FnOnce(),
) -> Result<UnixListener> {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};

    let refuse_unleased = || {
        anyhow::anyhow!(
            "Unleased socket at {}; stop the old {role}, remove the socket, then retry",
            socket.display()
        )
    };
    match std::fs::symlink_metadata(socket) {
        Ok(metadata) => {
            anyhow::ensure!(
                metadata.file_type().is_socket(),
                "refusing to replace a non-socket path: {}",
                socket.display()
            );
            // An empty lease file (including one created by a refused bind) is
            // not proof. Legacy listeners never cooperated with our lock.
            if socket_identity(&metadata) != previous_identity {
                return Err(refuse_unleased());
            }
            match std::os::unix::net::UnixStream::connect(socket) {
                Ok(_) => anyhow::bail!("a {role} is already listening on {}", socket.display()),
                Err(error) if error.kind() == ConnectionRefused => {
                    match std::fs::symlink_metadata(socket) {
                        Ok(current) if socket_identity(&current) == previous_identity => {
                            std::fs::remove_file(socket)?;
                        }
                        Err(error) if error.kind() == NotFound => {}
                        Ok(_) => return Err(refuse_unleased()),
                        Err(error) => return Err(error.into()),
                    }
                }
                Err(error) if error.kind() == NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("probing {}", socket.display()))
                }
            }
        }
        Err(error) if error.kind() == NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // Publish only a chmod'ed socket. Binding in a private staging directory
    // avoids a process-global umask change while other async tasks create files.
    struct Staging(std::path::PathBuf);
    impl Drop for Staging {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.join("s"));
            let _ = std::fs::remove_dir(&self.0);
        }
    }
    let staging = loop {
        let path = socket
            .parent()
            .unwrap()
            .join(format!(".d{}", crate::random_hex(2)));
        let temporary = path.join("s");
        // SAFETY: sockaddr_un contains only integers and a byte array.
        let address = unsafe { std::mem::zeroed::<libc::sockaddr_un>() };
        anyhow::ensure!(
            temporary.as_os_str().len() < address.sun_path.len(),
            "staging socket path is too long for {} ({} bytes); use a shorter socket directory",
            socket.display(),
            temporary.as_os_str().len()
        );
        match std::fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => break Staging(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("creating socket staging directory {}", path.display())
                })
            }
        }
    };
    let temporary = staging.0.join("s");
    let listener =
        UnixListener::bind(&temporary).with_context(|| format!("binding {}", socket.display()))?;
    std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))?;
    record_identity(&socket_identity(&std::fs::symlink_metadata(&temporary)?))?;
    before_publish();
    match std::fs::hard_link(&temporary, socket) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            anyhow::bail!("a {role} is already listening on {}", socket.display());
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "publishing {}: the filesystem may not support hard links to sockets; use a --state-dir or --socket on a local filesystem",
                    socket.display()
                )
            })
        }
    }
    Ok(listener)
}

/// Longest summed timeout chain of a compound source operation, plus grace.
const COMPOUND_CALL_DEADLINE: Duration = Duration::from_secs(100);

fn call_deadline(value: &serde_json::Value) -> Duration {
    // Owner HTTP calls have a deadline. MCP answer waits keep their requested
    // long-poll duration, plus transport grace, instead of being cut short.
    let grace = Duration::from_secs(30);
    let wait = if value["op"] == "agent" {
        &value["request"]
    } else {
        value
    };
    if wait["op"] == "wait_answer" {
        Duration::from_millis(wait["wait_ms"].as_u64().unwrap_or(0)).saturating_add(grace)
    } else if matches!(
        value["op"].as_str(),
        Some(
            "resolve_map_decision"
                | "preview_source"
                | "launch_source"
                | "register_map"
                | "refresh_map"
                | "register_artifact_map"
                | "preview_artifact_map"
        )
    ) {
        // These chain several source and observation-lock waits (up to about
        // 70 s with the hub's own per-step timeouts); cutting them off at 30 s
        // reports a false failure while the handler still commits.
        COMPOUND_CALL_DEADLINE
    } else {
        grace
    }
}

/// One-shot client used by the HTTP service.
pub async fn call<T: Serialize>(socket: &Path, req: &T) -> Result<serde_json::Value> {
    let value = serde_json::to_value(req)?;
    let mut line = serde_json::to_vec(&value)?;
    line.push(b'\n');
    if line.len() as u64 > MAX_LINE {
        return Ok(serde_json::to_value(oversized_line())?);
    }
    tokio::time::timeout(call_deadline(&value), async {
        let mut stream = UnixStream::connect(socket)
            .await
            .with_context(|| format!("hub daemon unreachable at {}", socket.display()))?;
        stream.write_all(&line).await?;
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).await?;
        anyhow::ensure!(
            reply.ends_with('\n'),
            "hub closed the connection before replying in full; the action may not have been applied"
        );
        serde_json::from_str(&reply).context("daemon sent invalid JSON")
    })
    .await
    .context("hub daemon response timed out; the request may still complete, so check its result before retrying")?
}
