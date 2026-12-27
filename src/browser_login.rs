//! Browser sessions and the single-use tickets that can open one. Only the private
//! local control socket can mint tickets; the daemon/MCP protocol has no mint
//! operation.
use anyhow::{ensure, Context, Result};
use ring::hmac;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

/// A session ends this long after the owner last used the page.
const IDLE_LIMIT: Duration = Duration::from_secs(8 * 60 * 60);
/// A session ends this long after sign-in, however much it is used.
const ABSOLUTE_LIMIT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

// Wall-clock times: the monotonic clock stops while a Mac sleeps, which would
// stretch both limits by the time asleep.
struct Session {
    signed_in: SystemTime,
    active: SystemTime,
}
impl Session {
    fn live(&self, now: SystemTime) -> bool {
        // A clock stepped backwards counts as no time passed.
        let age = |since| now.duration_since(since).unwrap_or_default();
        age(self.active) < IDLE_LIMIT && age(self.signed_in) < ABSOLUTE_LIMIT
    }
}

/// The signed-in browsers. Checking a session never extends it: only `touch`
/// does, so the page's polling cannot keep an unattended browser signed in.
#[derive(Default)]
pub struct Sessions(Mutex<HashMap<String, Session>>);
impl Sessions {
    /// Start a session and return its cookie value.
    pub fn open(&self, now: SystemTime) -> String {
        let mut sessions = self.0.lock().unwrap();
        sessions.retain(|_, session| session.live(now));
        let id = crate::random_hex(24);
        sessions.insert(
            id.clone(),
            Session {
                signed_in: now,
                active: now,
            },
        );
        id
    }
    /// Whether `id` is signed in and within both limits.
    pub fn live(&self, id: &str, now: SystemTime) -> bool {
        self.0
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|session| session.live(now))
    }
    /// Record the owner's activity. An expired session stays expired.
    pub fn touch(&self, id: &str, now: SystemTime) {
        if let Some(session) = self.0.lock().unwrap().get_mut(id) {
            if session.live(now) {
                session.active = now;
            }
        }
    }
    /// Sign one session out.
    pub fn end(&self, id: &str) {
        self.0.lock().unwrap().remove(id);
    }
    /// Sign every session out.
    pub fn end_all(&self) {
        self.0.lock().unwrap().clear();
    }
}

#[derive(Default)]
pub struct Tickets(Mutex<HashMap<String, Instant>>);
impl Tickets {
    pub fn mint(&self) -> String {
        let now = Instant::now();
        let mut tickets = self.0.lock().unwrap();
        tickets.retain(|_, expiry| *expiry > now);
        let ticket = crate::random_hex(32);
        tickets.insert(ticket.clone(), now + Duration::from_secs(60));
        ticket
    }
    /// Cancel every ticket not yet redeemed.
    pub fn revoke_all(&self) {
        self.0.lock().unwrap().clear();
    }
    pub fn redeem(&self, ticket: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .remove(ticket)
            .is_some_and(|expiry| expiry > Instant::now())
    }
}
fn proof(token: &str, message: &str) -> String {
    crate::hex(
        hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, token.as_bytes()),
            message.as_bytes(),
        )
        .as_ref(),
    )
}
fn verified(token: &str, message: &str, signature: &str) -> bool {
    let expected = proof(token, message);
    expected.len() == signature.len()
        && expected
            .bytes()
            .zip(signature.bytes())
            .fold(0u8, |v, (a, b)| v | (a ^ b))
            == 0
}
#[derive(Serialize, Deserialize)]
struct Mint {
    nonce: String,
    state_dir: String,
    proof: String,
}
#[derive(Serialize, Deserialize)]
struct Reply {
    url: String,
    proof: String,
}

pub async fn serve(
    listener: crate::daemon::BoundSocket,
    token: String,
    state_dir: String,
    address: SocketAddr,
    tickets: Arc<Tickets>,
) -> Result<()> {
    loop {
        let (stream, _) = crate::accept_unix(&listener).await;
        let (token, state_dir, tickets) = (token.clone(), state_dir.clone(), tickets.clone());
        tokio::spawn(async move {
            // Never log requests, replies or tickets, including parse errors.
            let _ = tokio::time::timeout(Duration::from_secs(3), async move {
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                (&mut stream).take(4096).read_line(&mut line).await?;
                let request: Mint = serde_json::from_str(&line)?;
                ensure!(
                    request.state_dir == state_dir && request.nonce.len() == 48,
                    "wrong hub"
                );
                ensure!(
                    verified(
                        &token,
                        &format!("mint:{}:{}", request.nonce, state_dir),
                        &request.proof
                    ),
                    "unauthorized"
                );
                let url = format!("http://{address}/login?ticket={}", tickets.mint());
                let reply = Reply {
                    proof: proof(&token, &format!("reply:{}:{url}", request.nonce)),
                    url,
                };
                let mut data = serde_json::to_vec(&reply)?;
                data.push(b'\n');
                stream.get_mut().write_all(&data).await?;
                Ok::<_, anyhow::Error>(())
            })
            .await;
        });
    }
}

/// Reuse the exact daemon socket path length, including a one-byte filename.
/// A permutation of its final filename byte avoids suffix overflow and makes
/// distinct daemon sockets map to distinct control sockets.
pub fn adjacent_socket(socket: &Path) -> Result<std::path::PathBuf> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let mut name = socket
        .file_name()
        .context("socket needs a filename")?
        .as_bytes()
        .to_vec();
    let last = name.last_mut().context("socket needs a filename")?;
    *last = match *last {
        127 => 1,
        46 => 48,
        128..=255 => *last ^ 1,
        other => other + 1,
    };
    // Dot and dot-dot are directory components, never socket filenames. Their
    // preimages can use the otherwise unreachable dot-name mapping instead.
    if name == b"." || name == b".." {
        *name.last_mut().unwrap() = b'0';
    }
    Ok(socket.with_file_name(std::ffi::OsString::from_vec(name)))
}

#[derive(Serialize, Deserialize)]
struct Locator {
    socket: std::path::PathBuf,
    inode: u64,
}

/// Only a stale socket with the same recorded path and inode belongs to this
/// state directory. The device number is not part of the identity: a reboot or
/// re-attached volume renumbers it, and older locators that recorded one still
/// parse because unknown fields are ignored. Never let generic stale-socket cleanup claim a path
/// derived next to an explicit daemon socket on behalf of an unrelated hub.
pub fn bind_control(dir: &Path, socket: &Path) -> Result<crate::daemon::BoundSocket> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let parent = socket
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let socket =
        std::fs::canonicalize(parent)?.join(socket.file_name().context("socket needs a filename")?);
    match std::fs::symlink_metadata(&socket) {
        Ok(metadata) => {
            let previous: Locator = serde_json::from_slice(
                &std::fs::read(crate::state::login_control_path(dir))
                    .context("refusing occupied login socket without selected-state ownership")?,
            )?;
            ensure!(
                metadata.file_type().is_socket()
                    && previous.socket == socket
                    && previous.inode == metadata.ino(),
                "refusing an unrelated occupied login control path"
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    crate::daemon::bind(&socket)
}

/// A locator is discovery data only. The token proof still authenticates the
/// selected hub, even when an explicit short daemon socket lives elsewhere.
pub fn publish_locator(dir: &Path, socket: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(socket)?;
    let locator = Locator {
        socket: socket.into(),
        inode: metadata.ino(),
    };
    let temporary = dir.join(format!(".login-control-{}", crate::random_hex(8)));
    let path = crate::state::login_control_path(dir);
    let replaced = crate::durable::replace(
        &path,
        serde_json::to_vec(&locator)?.as_slice(),
        crate::durable::Temp::Exclusive(&temporary),
    )?;
    match replaced.sync_error() {
        None => Ok(()),
        Some(source) => Err(crate::ChangeLanded { path, source }.into()),
    }
}

pub fn control_socket(dir: &Path) -> Result<std::path::PathBuf> {
    let locator: Locator =
        serde_json::from_slice(&std::fs::read(crate::state::login_control_path(dir))?)?;
    Ok(locator.socket)
}

/// Authenticate both directions without sending the long-lived token to a
/// socket that could belong to another state directory or process.
pub async fn mint(dir: &Path) -> Result<String> {
    Ok(mint_with_pid(dir).await?.url)
}

/// The authenticated reply and actual Unix peer must agree with the selected
/// native manager's PID before service-owned `open` trusts a running hub.
pub struct Minted {
    pub url: String,
    pub pid: u32,
}
pub async fn mint_with_pid(dir: &Path) -> Result<Minted> {
    let token = std::fs::read_to_string(crate::state::auth_token_path(dir))?;
    let token = token.trim();
    ensure!(!token.is_empty(), "empty hub token");
    let state_dir = dir
        .to_str()
        .context("state directory must be UTF-8")?
        .to_owned();
    let nonce = crate::random_hex(24);
    let request = Mint {
        proof: proof(token, &format!("mint:{nonce}:{state_dir}")),
        nonce: nonce.clone(),
        state_dir,
    };
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut stream = UnixStream::connect(control_socket(dir)?).await?;
        let pid = stream
            .peer_cred()?
            .pid()
            .context("local hub peer PID unavailable")?;
        ensure!(pid > 1, "invalid local hub peer PID");
        let mut data = serde_json::to_vec(&request)?;
        data.push(b'\n');
        stream.write_all(&data).await?;
        let mut line = String::new();
        BufReader::new(stream)
            .take(4096)
            .read_line(&mut line)
            .await?;
        let reply: Reply = serde_json::from_str(&line)?;
        ensure!(
            verified(token, &format!("reply:{nonce}:{}", reply.url), &reply.proof),
            "selected hub identity could not be verified"
        );
        let url = url::Url::parse(&reply.url)?;
        ensure!(
            url.scheme() == "http"
                && match url.host() {
                    Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                    Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                    _ => false,
                },
            "hub returned a non-loopback URL"
        );
        Ok(Minted {
            url: reply.url,
            pid: pid as u32,
        })
    })
    .await
    .context("local login control timed out")?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adjacent_names_preserve_length_without_directory_components() {
        let mut used = std::collections::HashSet::new();
        for name in ["hub.sock", "-", ".-", "s", "x.login", "0", "socket-é"] {
            let path = Path::new("/tmp").join(name);
            let adjacent = adjacent_socket(&path).unwrap();
            assert_eq!(path.as_os_str().len(), adjacent.as_os_str().len());
            assert_ne!(path, adjacent);
            assert!(adjacent.file_name().is_some());
            assert!(serde_json::to_string(&adjacent).is_ok());
            assert!(used.insert(adjacent));
        }
    }
    #[test]
    fn tickets_expire_replay_and_restart() {
        let tickets = Tickets::default();
        let ticket = tickets.mint();
        assert!(tickets.redeem(&ticket));
        assert!(!tickets.redeem(&ticket));
        tickets
            .0
            .lock()
            .unwrap()
            .insert("expired".into(), Instant::now() - Duration::from_secs(1));
        assert!(!tickets.redeem("expired"));
        assert!(!Tickets::default().redeem(&tickets.mint()));
    }
    #[test]
    fn redemption_is_atomic() {
        let tickets = Arc::new(Tickets::default());
        let ticket = tickets.mint();
        let workers: Vec<_> = (0..16)
            .map(|_| {
                let (tickets, ticket) = (tickets.clone(), ticket.clone());
                std::thread::spawn(move || tickets.redeem(&ticket))
            })
            .collect();
        assert_eq!(
            workers
                .into_iter()
                .filter_map(|w| w.join().ok())
                .filter(|v| *v)
                .count(),
            1
        );
    }
}

#[cfg(test)]
mod durability_tests {
    use super::*;
    #[test]
    fn a_failed_directory_sync_after_publishing_the_locator_says_it_landed() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("hub.sock");
        std::fs::write(&socket, b"").unwrap();
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            let error = publish_locator(dir.path(), &socket).unwrap_err();
            assert!(
                error.downcast_ref::<crate::ChangeLanded>().is_some(),
                "{error:#}"
            );
        }
        assert!(crate::state::login_control_path(dir.path()).exists());
        let _fault = crate::DirectorySyncFault::inject(libc::EINVAL);
        publish_locator(dir.path(), &socket).unwrap();
    }

    #[test]
    fn the_locator_is_private_and_lands_despite_a_sync_error_without_a_temp_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("hub.sock");
        std::fs::write(&socket, b"").unwrap();
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            let error = publish_locator(dir.path(), &socket).unwrap_err();
            let landed = error
                .downcast_ref::<crate::ChangeLanded>()
                .unwrap_or_else(|| panic!("not a ChangeLanded: {error:#}"));
            assert_eq!(landed.path, crate::state::login_control_path(dir.path()));
        }
        let path = crate::state::login_control_path(dir.path());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        assert!(
            control_socket(dir.path()).is_ok(),
            "the locator is readable"
        );
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2, "only the socket and the locator: {names:?}");
    }

    #[test]
    fn a_failed_locator_rename_removes_its_temp_file_and_is_not_a_landed_change() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("hub.sock");
        std::fs::write(&socket, b"").unwrap();
        let path = crate::state::login_control_path(dir.path());
        std::fs::create_dir(&path).unwrap();
        let error = publish_locator(dir.path(), &socket).unwrap_err();
        assert!(error.downcast_ref::<crate::ChangeLanded>().is_none());
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2, "no temp file left: {names:?}");
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn checking_a_session_does_not_keep_it_from_idling_out() {
        let sessions = Sessions::default();
        let start = SystemTime::now();
        let id = sessions.open(start);
        assert!(sessions.live(&id, start + IDLE_LIMIT - MINUTE));
        assert!(!sessions.live(&id, start + IDLE_LIMIT));
    }

    #[test]
    fn activity_extends_the_idle_limit_but_not_the_absolute_one() {
        let sessions = Sessions::default();
        let start = SystemTime::now();
        let id = sessions.open(start);
        let mut now = start;
        while now + IDLE_LIMIT - MINUTE < start + ABSOLUTE_LIMIT {
            now += IDLE_LIMIT - MINUTE;
            sessions.touch(&id, now);
            assert!(sessions.live(&id, now));
        }
        assert!(!sessions.live(&id, start + ABSOLUTE_LIMIT));
    }

    #[test]
    fn activity_cannot_revive_an_expired_session() {
        let sessions = Sessions::default();
        let start = SystemTime::now();
        let id = sessions.open(start);
        sessions.touch(&id, start + IDLE_LIMIT);
        assert!(!sessions.live(&id, start + IDLE_LIMIT));
    }
}
