//! End to end: real `drover hub` process, raw HTTP, fake Herdr fixture.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Hub {
    child: ChildGuard,
    port: u16,
    token: String,
    // Fields drop in declaration order: reap the child before removing its tools.
    _authentication: tempfile::TempDir,
}

/// Own the process from the instant spawn succeeds, including readiness failures.
struct ChildGuard(Child);
impl std::ops::Deref for ChildGuard {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}
impl std::ops::DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}
impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

fn failed_start_stderr(command: &mut Command, description: &str) -> String {
    let path = tempfile::NamedTempFile::new().unwrap();
    let mut child = ChildGuard(
        command
            .stdout(Stdio::null())
            .stderr(path.reopen().unwrap())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(!status.success(), "{description} unexpectedly succeeded");
            return std::fs::read_to_string(path.path()).unwrap();
        }
        assert!(
            Instant::now() < deadline,
            "{description} did not exit before the deadline"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_panicking_readiness_check_reaps_its_child() {
    let child = Command::new("sleep")
        .arg("30")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id() as libc::pid_t;
    let _ = std::panic::catch_unwind(move || {
        let _child = ChildGuard(child);
        panic!("synthetic readiness deadline");
    });
    // Always clean up even when verifying the unguarded, failing harness.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    if alive {
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
        }
    }
    assert!(!alive, "startup panic left its child alive");
}

struct ReadOnlyDirectory {
    path: std::path::PathBuf,
    permissions: std::fs::Permissions,
}
impl ReadOnlyDirectory {
    fn new(path: &std::path::Path) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::metadata(path).unwrap().permissions();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o500)).unwrap();
        Self {
            path: path.into(),
            permissions,
        }
    }
}
impl Drop for ReadOnlyDirectory {
    fn drop(&mut self) {
        if let Err(e) = std::fs::set_permissions(&self.path, self.permissions.clone()) {
            eprintln!("could not restore fixture permissions: {e}");
        }
    }
}

#[test]
fn permission_fault_modes_are_restored_after_a_panic() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let before = std::fs::metadata(path).unwrap().permissions();
    let _ = std::panic::catch_unwind(|| {
        let _restore = ReadOnlyDirectory::new(path);
        panic!("synthetic partial-write assertion");
    });
    let after = std::fs::metadata(path).unwrap().permissions().mode();
    std::fs::set_permissions(path, before.clone()).unwrap();
    assert_eq!(
        after,
        before.mode(),
        "panic left checkout permissions changed"
    );
}

fn read_line_with_timeout<R: Read + std::os::fd::AsRawFd>(
    reader: &mut std::io::BufReader<R>,
    timeout: Duration,
) -> std::io::Result<String> {
    use std::io::{BufRead, Error, ErrorKind};
    let fd = reader.get_ref().as_raw_fd();
    // SAFETY: fd belongs to the borrowed reader for this whole operation.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(Error::last_os_error());
    }
    let deadline = Instant::now() + timeout;
    let mut line = Vec::new();
    loop {
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => {
                return Err(Error::new(
                    ErrorKind::UnexpectedEof,
                    "MCP closed before replying",
                ))
            }
            Ok(_) if line.ends_with(b"\n") => {
                return String::from_utf8(line).map_err(|e| Error::new(ErrorKind::InvalidData, e))
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(e) => return Err(e),
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(Error::new(
                ErrorKind::TimedOut,
                "MCP response deadline elapsed",
            ));
        };
        let mut event = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: event is one initialized pollfd and fd remains owned by reader.
        let ready = unsafe {
            libc::poll(
                &mut event,
                1,
                remaining.as_millis().clamp(1, i32::MAX as u128) as i32,
            )
        };
        if ready == 0 {
            return Err(Error::new(
                ErrorKind::TimedOut,
                "MCP response deadline elapsed",
            ));
        }
        if ready < 0 {
            let error = Error::last_os_error();
            if error.kind() != ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

#[test]
fn a_partial_mcp_line_has_a_deadline_instead_of_hanging_the_suite() {
    let (reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
    writer.write_all(b"{\"result\":").unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let result = read_line_with_timeout(
            &mut std::io::BufReader::new(reader),
            Duration::from_millis(50),
        );
        tx.send(result).unwrap();
    });
    let result = rx.recv_timeout(Duration::from_millis(300));
    drop(writer);
    worker.join().unwrap();
    let error = result
        .expect("a partial MCP response ignored its deadline")
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
}

#[test]
fn fake_herdr_logging_resumes_after_the_lock_holder_dies() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let mut holder = ChildGuard(Command::new("python3").args(["-u", "-c",
        "import fcntl, signal, sys; log=open(sys.argv[1], 'a'); fcntl.flock(log, fcntl.LOCK_EX); print('locked'); signal.pause()"
    ]).arg(&log).stdout(Stdio::piped()).spawn().unwrap());
    let mut output = std::io::BufReader::new(holder.stdout.take().unwrap());
    assert_eq!(
        read_line_with_timeout(&mut output, Duration::from_secs(3)).unwrap(),
        "locked\n"
    );
    let mut fixture = ChildGuard(
        Command::new(FAKE_HERDR)
            .args(["--session", "demo", "api", "snapshot"])
            .env_remove("HERDR_SESSION")
            .env_remove("HERDR_SOCKET_PATH")
            .env("FAKE_HERDR_LOG", &log)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        assert!(
            fixture.try_wait().unwrap().is_none(),
            "fixture bypassed the held log lock"
        );
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 0);
        std::thread::sleep(Duration::from_millis(20));
    }
    holder.kill().unwrap();
    holder.wait().unwrap();
    wait_until("fixture to append after the lock holder was killed", || {
        fixture.try_wait().unwrap().is_some()
    });
    assert!(fixture.try_wait().unwrap().unwrap().success());
    assert_eq!(std::fs::read_to_string(log).unwrap(), "demo api snapshot\n");
}

fn configure_test_child(command: &mut Command, env: &[(&str, &str)]) {
    if let Some((_, log)) = env.iter().find(|(key, _)| *key == "TEST_STDERR_LOG") {
        command.stderr(std::fs::File::create(log).unwrap());
    }
    if let Some((_, limit)) = env.iter().find(|(key, _)| *key == "TEST_NOFILE_LIMIT") {
        use std::os::unix::process::CommandExt;
        let limit: libc::rlim_t = limit.parse().unwrap();
        // SAFETY: only the spawned child changes its descriptor limit.
        unsafe {
            command.pre_exec(move || {
                let limits = libc::rlimit {
                    rlim_cur: limit,
                    rlim_max: limit,
                };
                if libc::setrlimit(libc::RLIMIT_NOFILE, &limits) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
    }
}

#[test]
fn hub_and_spoke_survive_descriptor_exhaustion_and_accept_after_resources_return() {
    use std::os::unix::net::UnixStream;
    let mut failures = Vec::new();
    for spoke_mode in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("accept-errors");
        let env = [
            ("TEST_NOFILE_LIMIT", "48"),
            ("TEST_STDERR_LOG", log.to_str().unwrap()),
        ];
        let mut hub = None;
        let mut spoke = None;
        let (socket, child) = if spoke_mode {
            spoke = Some(start_spoke(dir.path(), &env));
            let spoke = spoke.as_mut().unwrap();
            (spoke.socket.clone(), &mut spoke.child)
        } else {
            hub = Some(start_with(dir.path(), "demo", &env));
            (hub_socket(dir.path()), &mut hub.as_mut().unwrap().child)
        };
        let mut connections = Vec::new();
        for _ in 0..80 {
            match UnixStream::connect(&socket) {
                Ok(stream) => connections.push(stream),
                Err(_) => break,
            }
        }
        std::thread::sleep(Duration::from_millis(300));
        if child.try_wait().unwrap().is_some() {
            failures.push(format!(
                "{} exited after descriptor exhaustion ({} held connections): {}",
                if spoke_mode { "spoke" } else { "hub" },
                connections.len(),
                std::fs::read_to_string(&log).unwrap_or_default()
            ));
            continue;
        }
        drop(connections);
        std::thread::sleep(Duration::from_millis(1200));
        // The kernel keeps the closed connections queued, so the daemon drains
        // them in a burst and can hit the limit again. On macOS an accept(2)
        // that fails with EMFILE also discards the connection at the head of
        // the queue, which can be this probe. Probe until one is answered.
        let request = if spoke_mode {
            r#"{"op":"hello"}"#
        } else {
            r#"{"op":"overview"}"#
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut attempts = Vec::new();
        loop {
            let reply = (|| -> Result<String, String> {
                let mut probe = UnixStream::connect(&socket).map_err(|e| e.to_string())?;
                probe
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .map_err(|e| e.to_string())?;
                writeln!(probe, "{request}").map_err(|e| e.to_string())?;
                let mut line = String::new();
                std::io::BufRead::read_line(&mut std::io::BufReader::new(probe), &mut line)
                    .map_err(|e| e.to_string())?;
                let value: serde_json::Value =
                    serde_json::from_str(&line).map_err(|e| format!("{e}: {line:?}"))?;
                if value["ok"] == true {
                    Ok(line)
                } else {
                    Err(line)
                }
            })();
            match reply {
                Ok(_) => break,
                Err(error) => attempts.push(error),
            }
            assert!(
                Instant::now() < deadline,
                "{} never answered after resources returned: {attempts:?}",
                if spoke_mode { "spoke" } else { "hub" }
            );
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "daemon exited while recovering: {attempts:?}"
        );
        #[cfg(target_os = "linux")]
        {
            use std::io::BufRead;
            let stderr = std::io::BufReader::new(std::fs::File::open(log).unwrap());
            let errors = stderr
                .lines()
                .map_while(Result::ok)
                .filter(|line| line.contains("Unix socket accept failed"))
                .take(8)
                .count();
            assert!(
                (1..8).contains(&errors),
                "expected bounded accept failures during exhaustion, got {errors}"
            );
        }
        drop(hub);
        drop(spoke);
    }
    assert!(failures.is_empty(), "{failures:?}");
}

/// A generated MCP config is created and then written, so it can exist while
/// still empty or partial. Ready means the whole JSON document is readable.
fn mcp_config_ready(path: &std::path::Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .is_some()
}

#[test]
fn a_partially_written_mcp_config_is_not_ready() {
    // Captured flake: remote_map_operations_claim_only_the_authoritative_spoke_checkout
    // panicked in McpClient::from_config with "EOF while parsing a value" because
    // the test started the client as soon as the file existed, before it was written.
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("run.json");
    assert!(!mcp_config_ready(&config));
    std::fs::write(&config, "").unwrap();
    assert!(!mcp_config_ready(&config), "an empty config is not ready");
    std::fs::write(&config, "{\"mcpServers\": {").unwrap();
    assert!(!mcp_config_ready(&config), "a partial config is not ready");
    std::fs::write(&config, "{\"mcpServers\":{}}").unwrap();
    assert!(mcp_config_ready(&config));
}

/// Each helper returns a path in the hub's tier layout under `root`, creating
/// the tier directory so tests can write there directly.
fn tier_file(root: &std::path::Path, tier: &str, name: &str) -> std::path::PathBuf {
    let dir = root.join(tier);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}
fn state_file(root: &std::path::Path) -> std::path::PathBuf {
    tier_file(root, "state", "state.json")
}
fn hub_socket(root: &std::path::Path) -> std::path::PathBuf {
    tier_file(root, "state", "hub.sock")
}
fn ledger_file(root: &std::path::Path) -> std::path::PathBuf {
    tier_file(root, "share", "ledger.jsonl")
}
fn registry_file(root: &std::path::Path) -> std::path::PathBuf {
    tier_file(root, "config", "registry.toml")
}
/// A store on the tier layout, as the hub opens it.
fn open_store(root: &std::path::Path) -> drover::state::Store {
    let registry = drover::registry::RegistryHandle::open(&registry_file(root)).unwrap();
    drover::state::Store::open_full(state_file(root), registry, Some(ledger_file(root))).unwrap()
}
/// The id of the first project in the hub's registry.
fn first_project_id(root: &std::path::Path) -> serde_json::Value {
    let (registry, _) = drover::registry::load(&registry_file(root))
        .unwrap()
        .unwrap();
    serde_json::json!(registry.projects[0].id)
}

fn start(dir: &std::path::Path, session: &str) -> Hub {
    start_with(dir, session, &[])
}

const FAKE_HERDR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-herdr.sh");

fn start_with(dir: &std::path::Path, session: &str, env: &[(&str, &str)]) -> Hub {
    start_bin(dir, session, FAKE_HERDR, env)
}

fn start_bin(dir: &std::path::Path, session: &str, bin: &str, env: &[(&str, &str)]) -> Hub {
    start_args(dir, session, bin, env, &[])
}

fn start_args(
    dir: &std::path::Path,
    session: &str,
    bin: &str,
    env: &[(&str, &str)],
    extra: &[String],
) -> Hub {
    start_selection(dir, Some(session), bin, env, extra)
}

fn start_selection(
    dir: &std::path::Path,
    session: Option<&str>,
    bin: &str,
    env: &[(&str, &str)],
    extra: &[String],
) -> Hub {
    let authentication = synthetic_authentication();
    let authentication_path = synthetic_authentication_path(authentication.path(), env);
    let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
    configure_test_child(&mut command, env);
    command
        .env(
            "FAKE_HERDR_WORKSPACES",
            dir.join("fake-herdr-workspaces.json"),
        )
        .envs(env.iter().copied())
        .env("PATH", authentication_path)
        .args(["hub", "--state-dir"])
        .arg(dir);
    if let Some(session) = session {
        command.args(["--herdr-session", session]);
    }
    if env.iter().any(|(key, _)| *key == "TEST_UMASK_022") {
        use std::os::unix::process::CommandExt;
        // SAFETY: umask is async-signal-safe and runs only in the child.
        unsafe {
            command.pre_exec(|| {
                libc::umask(0o022);
                Ok(())
            });
        }
    }
    let mut child = ChildGuard(
        command
            .args(["--herdr-bin", bin, "--listen", "127.0.0.1:0"])
            .args(extra)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut banner = std::io::BufReader::new(child.stdout.take().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut port = None;
    loop {
        let line = read_line_with_timeout(
            &mut banner,
            deadline.saturating_duration_since(Instant::now()),
        )
        .expect("hub exited or timed out before startup banner");
        let line = line.trim();
        if let Some(address) = line.strip_prefix("web UI:").map(str::trim) {
            let addr = address
                .strip_prefix("http://")
                .unwrap()
                .parse::<std::net::SocketAddr>()
                .unwrap();
            port = Some(addr.port());
        }
        if let Some(token) = line.strip_prefix("login token:").map(str::trim) {
            return Hub {
                _authentication: authentication,
                child,
                port: port.expect("startup banner did not report its listen port"),
                token: token.to_owned(),
            };
        }
    }
}

// Only synthetic fixture children inherit these strict, owned status commands.
// They never run an upstream CLI, login, model or native agent process.
fn synthetic_authentication() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new()
        .prefix("drover-synthetic-auth-")
        .tempdir_in("/tmp")
        .unwrap();
    for (cli, version) in [
        ("claude", "2.1.336"),
        ("codex", "0.173.0"),
        ("opencode", "1.0.204"),
    ] {
        let group = if cli == "codex" { "login" } else { "auth" };
        let root = if cli == "opencode" {
            "opencode auth"
        } else {
            group
        };
        let status = if cli == "opencode" {
            "opencode auth list"
        } else {
            "status"
        };
        let script = format!(
            r#"#!/bin/sh
if [ "$#" = 1 ] && [ "$1" = --version ]; then printf '%s\n' '{version}'; exit 0; fi
if [ "$#" = 1 ] && [ "$1" = --help ]; then printf 'Commands:\n  {root}  Owned interface\n'; exit 0; fi
if [ "$#" = 2 ] && [ "$1 $2" = '{group} --help' ]; then printf 'Commands:\n  {status}  Owned read-only status\n'; exit 0; fi
case "{cli}:$1:$2:$#" in
 claude:auth:status:2) printf '%s\n' '{{"loggedIn":true,"authMethod":"claude.ai"}}'; exit 0;;
 codex:login:status:2) printf 'Logged in using ChatGPT\n' >&2; exit 0;;
 opencode:auth:list:2) printf '%s\n' '{{"providers":["owned-synthetic"]}}'; exit 0;;
esac
exit 93
"#
        );
        let path = dir.path().join(cli);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir
}
fn synthetic_authentication_path(
    owned: &std::path::Path,
    env: &[(&str, &str)],
) -> std::ffi::OsString {
    let previous = env
        .iter()
        .find_map(|(key, value)| (*key == "PATH").then_some(std::ffi::OsString::from(*value)))
        .unwrap_or_else(|| std::env::var_os("PATH").unwrap_or_default());
    std::env::join_paths(
        std::iter::once(owned.to_path_buf()).chain(std::env::split_paths(&previous)),
    )
    .unwrap()
}

/// Returns (status, headers-lowercased, body).
// Existing non-authentication scenarios explicitly consent only to the exact
// challenge returned for their original request. No launch mutation is retried.
fn req(
    port: u16,
    method: &str,
    path: &str,
    host: &str,
    cookie: Option<&str>,
    body: Option<&str>,
) -> (u16, String, String) {
    let response = req_raw(port, method, path, host, cookie, body);
    let launch_path = path == "/api/source-launches"
        || path == "/api/continuation-requests"
        || path.strip_prefix("/api/workstreams/").is_some_and(|rest| {
            rest.split_once('/').is_some_and(|(id, action)| {
                !id.is_empty() && matches!(action, "runs" | "workflow-runs")
            })
        });
    if method != "POST" || response.0 != 400 || !launch_path {
        return response;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&response.2) else {
        return response;
    };
    if !matches!(
        value["authentication"]["status"].as_str(),
        Some("signed_in" | "unable_to_determine")
    ) {
        return response;
    }
    let Some(id) = value
        .get("confirmation_id")
        .and_then(|v| v.as_str())
        .filter(|_| value.get("authentication").is_some())
    else {
        return response;
    };
    let confirm = serde_json::json!({"confirmation_id":id}).to_string();
    let (status, headers, body) = req_raw(
        port,
        "POST",
        "/api/authentication/confirm",
        host,
        cookie,
        Some(&confirm),
    );
    let value = serde_json::from_str::<serde_json::Value>(&body).unwrap();
    (
        status,
        headers,
        value.get("result").map(|v| v.to_string()).unwrap_or(body),
    )
}

// A bounded mock HTTP peer verifies the fixture's consent transport itself;
// it does not start a hub, native CLI, model, service or SSH process.
fn authentication_fixture_peer(
    replies: Vec<(u16, serde_json::Value)>,
) -> (u16, std::thread::JoinHandle<Vec<String>>) {
    use std::io::BufRead;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let worker = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, reply) in replies {
            let deadline = Instant::now() + Duration::from_secs(3);
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // An accepted socket inherits the listener's non-blocking
                        // mode on macOS, which turns the read timeout below into an
                        // immediate WouldBlock whenever the request has not yet
                        // arrived (a loaded machine).
                        stream.set_nonblocking(false).unwrap();
                        break stream;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "fixture consent did not send its expected single request"
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("fixture accept failed: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = std::io::BufReader::new(stream);
            let mut request = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap();
                }
                request.push_str(&line);
                if line == "\r\n" {
                    break;
                }
                assert!(request.len() < 16384);
            }
            assert!(length <= 65536, "fixture request exceeded its bounded body");
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            request.push_str(std::str::from_utf8(&body).unwrap());
            requests.push(request);
            let body = reply.to_string();
            write!(reader.get_mut(),"HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
        requests
    });
    (port, worker)
}

#[test]
fn synthetic_consent_confirms_exact_challenge_without_resending_launch_payload() {
    let original = r#"{"request_id":"immutable-request","expected":{"private_prompt":"preserve exactly","revision":7}}"#;
    let (port, peer) = authentication_fixture_peer(vec![
        (
            400,
            serde_json::json!({"ok":false,"authentication":{"status":"unable_to_determine"},"confirmation_id":"opaque-exact-challenge"}),
        ),
        (
            200,
            serde_json::json!({"ok":true,"result":{"ok":true,"run":{"id":"accepted-once"}}}),
        ),
    ]);
    let reply = req(
        port,
        "POST",
        "/api/source-launches",
        &format!("127.0.0.1:{port}"),
        Some("fixture-cookie"),
        Some(original),
    );
    assert_eq!(reply.0, 200);
    assert_eq!(json(&reply.2)["run"]["id"], "accepted-once");
    let sent = peer.join().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].starts_with("POST /api/source-launches HTTP/1.1\r\n"));
    assert_eq!(sent[0].split_once("\r\n\r\n").unwrap().1, original);
    assert!(sent[1].starts_with("POST /api/authentication/confirm HTTP/1.1\r\n"));
    assert!(sent[1].contains("Cookie: fixture-cookie\r\n"));
    assert_eq!(
        json(sent[1].split_once("\r\n\r\n").unwrap().1),
        serde_json::json!({"confirmation_id":"opaque-exact-challenge"})
    );
}

#[test]
fn synthetic_consent_cannot_hide_blocking_status_or_confirm_unrelated_mutations() {
    for (path, status) in [
        ("/api/source-launches", "missing"),
        ("/api/continuation-requests", "signed_out"),
        ("/api/workstreams/w/runs", "unsupported"),
        ("/api/projects", "unable_to_determine"),
    ] {
        // Even an erroneous server-supplied ID cannot let this fixture helper
        // turn a blocking result or unrelated mutation into a consent.
        let blocked = serde_json::json!({"ok":false,"authentication":{"status":status},"confirmation_id":"must-not-be-used"});
        let (port, peer) = authentication_fixture_peer(vec![(400, blocked.clone())]);
        let reply = req(
            port,
            "POST",
            path,
            &format!("127.0.0.1:{port}"),
            Some("fixture-cookie"),
            Some("{}"),
        );
        assert_eq!(reply.0, 400);
        assert_eq!(json(&reply.2), blocked);
        assert_eq!(peer.join().unwrap().len(), 1);
    }
}

#[test]
fn synthetic_status_tools_refuse_login_model_and_unknown_arguments() {
    let owned = synthetic_authentication();
    for cli in ["claude", "codex", "opencode"] {
        for args in [
            &["auth", "login"][..],
            &["login"][..],
            &["--prompt", "must-not-run"][..],
            &["auth", "status", "unexpected"][..],
        ] {
            let output = Command::new(owned.path().join(cli))
                .args(args)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(93),
                "synthetic {cli} accepted {args:?}"
            );
            assert!(output.stdout.is_empty() && output.stderr.is_empty());
        }
    }
}

fn req_raw(
    port: u16,
    method: &str,
    path: &str,
    host: &str,
    cookie: Option<&str>,
    body: Option<&str>,
) -> (u16, String, String) {
    req_with(port, method, path, host, cookie, body, &[])
}

fn req_with(
    port: u16,
    method: &str,
    path: &str,
    host: &str,
    cookie: Option<&str>,
    body: Option<&str>,
    extra: &[(&str, &str)],
) -> (u16, String, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.set_write_timeout(Some(Duration::from_secs(30))).unwrap();
    let body = body.unwrap_or("");
    let mut r = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    if let Some(c) = cookie {
        r += &format!("Cookie: {c}\r\n");
    }
    for (name, value) in extra {
        r += &format!("{name}: {value}\r\n");
    }
    if !body.is_empty() {
        r += &format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
    }
    s.write_all(format!("{r}\r\n{body}").as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, head.to_lowercase(), body.to_string())
}

fn login(h: &Hub) -> String {
    let host = format!("127.0.0.1:{}", h.port);
    let (st, head, _) = req(
        h.port,
        "POST",
        "/api/login",
        &host,
        None,
        Some(&format!(r#"{{"token":"{}"}}"#, h.token)),
    );
    assert_eq!(st, 200);
    let c = head.lines().find(|l| l.starts_with("set-cookie:")).unwrap();
    assert!(c.contains("httponly") && c.contains("samesite=strict"));
    c["set-cookie:".len()..]
        .trim()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).unwrap()
}

#[test]
fn two_hubs_on_one_host_keep_independent_browser_sessions() {
    let first_dir = tempfile::tempdir().unwrap();
    let second_dir = tempfile::tempdir().unwrap();
    let first = start(first_dir.path(), "demo");
    let second = start(second_dir.path(), "demo");
    let mut cookies = std::collections::BTreeMap::new();
    for hub in [&first, &second] {
        let cookie = login(hub);
        let (name, value) = cookie.split_once('=').unwrap();
        cookies.insert(name.to_owned(), value.to_owned());
    }
    let cookie = cookies
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ");
    for hub in [&first, &second] {
        let host = format!("127.0.0.1:{}", hub.port);
        let (status, _, body) = req(hub.port, "GET", "/api/session", &host, Some(&cookie), None);
        assert_eq!(status, 200);
        assert_eq!(json(&body)["authenticated"], true, "hub on {}", hub.port);
    }
}

#[test]
fn hub_start_uses_the_childs_ephemeral_listen_port() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let state = dir.path().join("hub");
    let injection = if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    };
    let env = [
        (injection, shim.to_str().unwrap()),
        ("TEST_REQUIRE_EPHEMERAL_LISTEN", "1"),
    ];
    let first = start_with(&state, "demo", &env);
    assert_ne!(first.port, 0);
    login(&first);
    drop(first);
    let second = start_with(&state, "demo", &env);
    assert_ne!(second.port, 0);
    login(&second);
}

#[test]
fn loopback_host_headers_match_the_supported_listen_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let hub = start(dir.path(), "demo");
    for host in [
        "127.0.0.2:8080",
        "LOCALHOST:8080",
        "localhost.:8080",
        "[0:0:0:0:0:0:0:1]:8080",
    ] {
        assert_eq!(req(hub.port, "GET", "/", host, None, None).0, 200, "{host}");
    }
    for host in [
        "128.0.0.1",
        "localhost.example",
        "[::2]:8080",
        "[::1]suffix",
        "[::1]junk:8080",
        "[::1].:8080",
        "[::1]evil.com:8080",
    ] {
        assert_eq!(req(hub.port, "GET", "/", host, None, None).0, 403, "{host}");
    }
}

#[test]
fn state_changing_requests_must_come_from_the_hubs_own_origin() {
    // F2b #6: a credentialed no-cors POST from another port must not run.
    let dir = tempfile::tempdir().unwrap();
    let hub = start(dir.path(), "demo");
    let session = login(&hub);
    let host = format!("localhost:{}", hub.port);
    let own_origin = format!("http://{host}");
    let status = |extra: &[(&str, &str)]| {
        req_with(
            hub.port,
            "POST",
            "/api/runs/run_missing/restore",
            &host,
            Some(&session),
            None,
            extra,
        )
        .0
    };
    for foreign in [
        vec![("Origin", "http://localhost:3000")],
        vec![("Origin", "null")],
        vec![("Origin", "http://evil.example")],
        vec![("Sec-Fetch-Site", "same-site")],
        vec![("Sec-Fetch-Site", "cross-site")],
        vec![
            ("Origin", own_origin.as_str()),
            ("Sec-Fetch-Site", "same-site"),
        ],
    ] {
        assert_eq!(status(&foreign), 403, "{foreign:?}");
    }
    for own in [
        vec![],
        vec![("Origin", own_origin.as_str())],
        vec![("Sec-Fetch-Site", "same-origin")],
        vec![("Sec-Fetch-Site", "none")],
    ] {
        assert_ne!(status(&own), 403, "{own:?}");
    }
    // Sign-in is a state change too.
    let (login_status, _, _) = req_with(
        hub.port,
        "POST",
        "/api/login",
        &host,
        None,
        Some(&format!(r#"{{"token":"{}"}}"#, hub.token)),
        &[("Origin", "http://localhost:3000")],
    );
    assert_eq!(login_status, 403);
    // Reads are unaffected.
    let (read, _, _) = req_with(
        hub.port,
        "GET",
        "/api/overview",
        &host,
        Some(&session),
        None,
        &[("Origin", "http://localhost:3000")],
    );
    assert_eq!(read, 200);
}

#[test]
fn every_response_forbids_framing() {
    // F2b #14.
    let dir = tempfile::tempdir().unwrap();
    let hub = start(dir.path(), "demo");
    let session = login(&hub);
    let host = format!("127.0.0.1:{}", hub.port);
    for (path, cookie, host) in [
        ("/", None, host.as_str()),
        ("/api/overview", None, host.as_str()),
        ("/api/overview", Some(session.as_str()), host.as_str()),
        ("/", None, "evil.example"),
    ] {
        let (_, head, _) = req(hub.port, "GET", path, host, cookie, None);
        assert!(head.contains("x-frame-options: deny"), "{path}: {head}");
        assert!(
            head.contains("content-security-policy: frame-ancestors 'none'"),
            "{path}: {head}"
        );
    }
}

#[test]
fn a_same_named_cookie_planted_with_another_path_cannot_lock_the_owner_out() {
    // F2b #7: browsers list the longer Path first; any live session must do.
    let dir = tempfile::tempdir().unwrap();
    let hub = start(dir.path(), "demo");
    let session = login(&hub);
    let name = session.split_once('=').unwrap().0;
    let planted = format!("{name}=planted; {session}");
    let (status, _, body) = req(
        hub.port,
        "GET",
        "/api/overview",
        "localhost",
        Some(&planted),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, _) = req(
        hub.port,
        "GET",
        "/api/overview",
        "localhost",
        Some(&format!("{name}=planted")),
        None,
    );
    assert_eq!(status, 401);
}

#[test]
fn session_cookie_authenticates_alongside_other_cookie_bytes_and_headers() {
    let dir = tempfile::tempdir().unwrap();
    let hub = start(dir.path(), "demo");
    let session = login(&hub);
    for cookies in [
        format!("other=é; {session}"),
        format!("other=value\r\nCookie: {session}"),
    ] {
        let (status, _, body) = req(
            hub.port,
            "GET",
            "/api/overview",
            "localhost",
            Some(&cookies),
            None,
        );
        assert_eq!(status, 200, "{cookies:?}: {body}");
    }
}

#[test]
fn full_flow_with_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = start(dir.path(), "demo");
    let host = format!("127.0.0.1:{}", h.port);

    // Unauthenticated API and bad token are rejected; UI shell is served.
    assert_eq!(
        req(h.port, "GET", "/api/overview", &host, None, None).0,
        401
    );
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/login",
            &host,
            None,
            Some(r#"{"token":"wrong"}"#)
        )
        .0,
        401
    );
    assert_eq!(req(h.port, "GET", "/", &host, None, None).0, 200);
    // Non-loopback Host header is refused.
    assert_eq!(req(h.port, "GET", "/", "evil.example", None, None).0, 403);

    let cookie = login(&h);
    let c = Some(cookie.as_str());
    let (st, _, b) = req(
        h.port,
        "POST",
        "/api/projects",
        &host,
        c,
        Some(r#"{"name":"Alpha"}"#),
    );
    assert_eq!(st, 200, "{b}");
    let pid = json(&b)["project"]["id"].as_str().unwrap().to_string();
    let (st, _, _) = req(
        h.port,
        "POST",
        &format!("/api/projects/{pid}/workstreams"),
        &host,
        c,
        Some(r#"{"name":"feature-x"}"#),
    );
    assert_eq!(st, 200);
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/projects/nope/workstreams",
            &host,
            c,
            Some(r#"{"name":"x"}"#)
        )
        .0,
        400
    );
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/projects",
            &host,
            c,
            Some(r#"{"name":"  "}"#)
        )
        .0,
        400
    );

    // Live panes from the fixture.
    let (st, _, b) = req(h.port, "GET", "/api/panes", &host, c, None);
    assert_eq!(st, 200);
    let v = json(&b);
    assert_eq!(v["panes"].as_array().unwrap().len(), 2);
    assert_eq!(v["panes"][0]["agent"], "claude");
    assert!(v["error"].is_null());

    // Restart: same state dir, state survives and the token is reused.
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h2 = start(dir.path(), "demo");
    assert_eq!(h2.token, h.token);
    let host2 = format!("127.0.0.1:{}", h2.port);
    // Old session cookie does not survive (sessions are in memory).
    assert_eq!(req(h2.port, "GET", "/api/overview", &host2, c, None).0, 401);
    let cookie2 = login(&h2);
    let (_, _, b) = req(
        h2.port,
        "GET",
        "/api/overview",
        &host2,
        Some(&cookie2),
        None,
    );
    let v = json(&b);
    assert_eq!(v["projects"][0]["name"], "Alpha");
    assert_eq!(v["workstreams"][0]["name"], "feature-x");
    assert_eq!(v["workstreams"][0]["project_id"], pid);
}

#[test]
fn unavailable_session_shows_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "ghost");
    let host = format!("127.0.0.1:{}", h.port);
    let cookie = login(&h);
    let (st, _, b) = req(h.port, "GET", "/api/panes", &host, Some(&cookie), None);
    assert_eq!(st, 200);
    let v = json(&b);
    assert!(v["panes"].is_null());
    assert_eq!(v["error"]["kind"], "unavailable");
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(
        msg.contains("ghost") && msg.contains("no running herdr server"),
        "{msg}"
    );
}

#[test]
fn missing_herdr_binary_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let h = start_bin(dir.path(), "demo", "/nonexistent/herdr", &[]);
    let host = format!("127.0.0.1:{}", h.port);
    let cookie = login(&h);
    let (_, _, b) = req(h.port, "GET", "/api/panes", &host, Some(&cookie), None);
    assert_eq!(json(&b)["error"]["kind"], "not_installed");
}

#[test]
fn refuses_non_loopback_listen() {
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
    command.args(["hub", "--state-dir"]).arg(dir.path()).args([
        "--herdr-session",
        "demo",
        "--listen",
        "0.0.0.0:0",
    ]);
    let stderr = failed_start_stderr(&mut command, "non-loopback hub");
    assert!(stderr.contains("loopback"), "{stderr}");
}

#[test]
fn a_bad_registry_refuses_hub_start_and_doctor_names_the_line() {
    let dir = tempfile::tempdir().unwrap();
    let bad =
        "[[projects]]\nid = \"p1\"\nname = \"A\"\n\n[[projects]]\nid = \"p1\"\nname = \"B\"\n";
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    let registry = registry_file(dir.path());
    std::fs::write(&registry, bad).unwrap();
    let mut hub = Command::new(env!("CARGO_BIN_EXE_drover"));
    hub.args(["hub", "--state-dir"]).arg(dir.path()).args([
        "--listen",
        "127.0.0.1:0",
        "--herdr-session",
        "demo",
        "--herdr-bin",
        FAKE_HERDR,
    ]);
    let stderr = failed_start_stderr(&mut hub, "hub with a duplicate registry id");
    assert!(stderr.contains("registry.toml:5"), "{stderr}");
    assert!(stderr.contains("duplicate projects id `p1`"), "{stderr}");
    assert_eq!(std::fs::read_to_string(&registry).unwrap(), bad);
    let checks = doctor_output(&["--state-dir", dir.path().to_str().unwrap()]);
    let check = diagnostic(&checks, "registry file");
    assert_eq!(check["outcome"], "fail", "{check}");
    assert!(
        check["detail"]
            .as_str()
            .unwrap()
            .contains("registry.toml:5"),
        "{check}"
    );
}

#[test]
fn a_bad_config_toml_refuses_hub_start_and_doctor_names_the_line() {
    let dir = tempfile::tempdir().unwrap();
    let bad = "[restart]\nherdr_session = \"x\"\ncolour = 1\n";
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    let config = dir.path().join("config").join("config.toml");
    std::fs::write(&config, bad).unwrap();
    let mut hub = Command::new(env!("CARGO_BIN_EXE_drover"));
    hub.args(["hub", "--state-dir"]).arg(dir.path()).args([
        "--listen",
        "127.0.0.1:0",
        "--herdr-bin",
        FAKE_HERDR,
    ]);
    let stderr = failed_start_stderr(&mut hub, "hub with an unknown config key");
    assert!(stderr.contains("config.toml:3"), "{stderr}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), bad);
    let checks = doctor_output(&["--state-dir", dir.path().to_str().unwrap()]);
    let check = diagnostic(&checks, "configuration files");
    assert_eq!(check["outcome"], "fail", "{check}");
    assert!(
        check["detail"].as_str().unwrap().contains("config.toml:3"),
        "{check}"
    );
}

/// A one-directory install: state, ledger and config directly in `root`.
fn legacy_install(root: &std::path::Path) -> String {
    let mut store = drover::state::Store::open(root.join("state.json")).unwrap();
    let project = store.create_project("Legacy project").unwrap();
    store.create_workstream(&project.id, "Legacy work").unwrap();
    let mut document = drover::settings::Document::default();
    document.config.defaults.agent_kind = drover::state::AgentKind::Research;
    std::fs::write(
        root.join("config.json"),
        serde_json::to_vec(&document).unwrap(),
    )
    .unwrap();
    project.id
}

fn doctor_fix(root: &std::path::Path, extra: &[&str]) -> (bool, String, serde_json::Value) {
    let authentication = synthetic_authentication();
    let output = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args([
            "doctor",
            "--cli",
            "claude",
            "--herdr-bin",
            FAKE_HERDR,
            "--herdr-session",
            "demo",
            "--state-dir",
        ])
        .arg(root)
        .env(
            "PATH",
            synthetic_authentication_path(authentication.path(), &[]),
        )
        .args(extra)
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        serde_json::from_slice(&output.stdout).unwrap_or(serde_json::Value::Null),
    )
}

#[test]
fn the_hub_refuses_a_legacy_layout_and_names_the_migration() {
    let dir = tempfile::tempdir().unwrap();
    legacy_install(dir.path());
    let before = std::fs::read(dir.path().join("state.json")).unwrap();
    let mut hub = Command::new(env!("CARGO_BIN_EXE_drover"));
    hub.args(["hub", "--state-dir"]).arg(dir.path()).args([
        "--listen",
        "127.0.0.1:0",
        "--herdr-bin",
        FAKE_HERDR,
    ]);
    let stderr = failed_start_stderr(&mut hub, "hub on a legacy layout");
    assert!(stderr.contains("drover doctor --fix --yes"), "{stderr}");
    assert_eq!(
        std::fs::read(dir.path().join("state.json")).unwrap(),
        before
    );
    assert!(!dir.path().join("state").exists(), "nothing was created");
}

#[test]
fn doctor_migrates_the_legacy_layout_only_with_yes_and_then_the_hub_starts() {
    let dir = tempfile::tempdir().unwrap();
    let project = legacy_install(dir.path());
    let root = dir.path();
    // Plain doctor reports it and creates nothing.
    let (ok, _, checks) = doctor_fix(root, &[]);
    assert!(!ok);
    let found = diagnostic(&checks, "legacy data layout");
    assert_eq!(found["outcome"], "fail", "{found}");
    assert!(found["detail"]
        .as_str()
        .unwrap()
        .contains("doctor --fix --yes"));
    assert!(!root.join("config").exists());
    // Without --yes it is skipped; with --dry-run it prints the steps.
    let (_, stderr, _) = doctor_fix(root, &["--fix"]);
    assert!(stderr.contains("skipped, needs --yes"), "{stderr}");
    assert!(!root.join("config").exists());
    let (_, stderr, _) = doctor_fix(root, &["--fix", "--yes", "--dry-run"]);
    assert!(stderr.contains("would run: create "), "{stderr}");
    assert!(stderr.contains("would run: retire "), "{stderr}");
    assert!(!root.join("config").exists() && root.join("state.json").exists());
    // --fix --yes migrates and the re-check is clean.
    let (ok, stderr, checks) = doctor_fix(root, &["--fix", "--yes"]);
    assert!(
        stderr.contains("migrated; the legacy files are kept at"),
        "{stderr}"
    );
    assert!(
        checks
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["check"] != "legacy data layout"),
        "{checks}"
    );
    let _ = ok;
    let registry = std::fs::read_to_string(registry_file(root)).unwrap();
    assert!(registry.contains("Legacy project"), "{registry}");
    assert!(root.join("config/settings.toml").is_file());
    assert!(state_file(root).is_file());
    assert!(ledger_file(root).is_file());
    assert!(!root.join("state.json").exists(), "retired, not deleted");
    let retired: Vec<_> = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().contains(".migrated-"))
        .collect();
    assert_eq!(retired.len(), 1);
    assert!(retired[0].join("MIGRATED.txt").is_file());
    assert!(retired[0].join("state.json").is_file(), "the backup stays");
    // A rerun does nothing.
    let (_, stderr, _) = doctor_fix(root, &["--fix", "--yes"]);
    assert!(!stderr.contains("migrated"), "{stderr}");
    // The hub starts on the new tiers and sees the migrated project.
    let h = start(root, "demo");
    let cookie = login(&h);
    let overview = get(&h, &cookie, "/api/overview");
    assert_eq!(overview["projects"][0]["id"], project);
    assert_eq!(overview["projects"][0]["name"], "Legacy project");
}

#[test]
fn xdg_variables_and_the_override_root_select_the_tiers() {
    // Short paths: the default tier holds the hub socket.
    let short = || {
        tempfile::Builder::new()
            .prefix("dx")
            .tempdir_in("/tmp")
            .unwrap()
    };
    let home = short();
    let xdg = short();
    let run = |envs: &[(&str, &std::path::Path)], args: &[&str]| {
        let authentication = synthetic_authentication();
        let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
        command
            .current_dir(home.path())
            .env("HOME", home.path())
            .env(
                "PATH",
                synthetic_authentication_path(authentication.path(), &[]),
            )
            .env("FAKE_HERDR_WORKSPACES", home.path().join("workspaces.json"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("DROVER_STATE_DIR");
        for (key, value) in envs {
            command.env(key, value);
        }
        command
            .args(["hub"])
            .args(args)
            .args([
                "--listen",
                "127.0.0.1:0",
                "--herdr-session",
                "demo",
                "--herdr-bin",
                FAKE_HERDR,
            ])
            .stdout(Stdio::piped());
        let mut child = ChildGuard(command.spawn().unwrap());
        let mut banner = std::io::BufReader::new(child.stdout.take().unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let line = read_line_with_timeout(
                &mut banner,
                deadline.saturating_duration_since(Instant::now()),
            )
            .unwrap_or_else(|e| panic!("hub banner for {envs:?} {args:?}: {e}"));
            if line.trim().starts_with("login token:") {
                return;
            }
        }
    };
    // No flag and no variables: ~/.config, ~/.local/state, ~/.local/share.
    run(&[], &[]);
    assert!(home.path().join(".config/drover/registry.toml").is_file());
    assert!(
        home.path().join(".local/state/drover/state.json").is_file()
            || home.path().join(".local/state/drover/auth-token").is_file()
    );
    assert!(
        !home.path().join("drover-data").exists(),
        "never the working directory"
    );
    // XDG variables relocate each tier.
    run(
        &[
            ("XDG_CONFIG_HOME", &xdg.path().join("c")),
            ("XDG_STATE_HOME", &xdg.path().join("s")),
            ("XDG_DATA_HOME", &xdg.path().join("d")),
        ],
        &[],
    );
    assert!(xdg.path().join("c/drover/registry.toml").is_file());
    assert!(xdg.path().join("s/drover/auth-token").is_file());
    assert!(xdg.path().join("d/drover").is_dir());
    // An override root beats the variables and holds all three tiers.
    let root = short();
    run(
        &[("XDG_CONFIG_HOME", &xdg.path().join("other"))],
        &["--state-dir", root.path().to_str().unwrap()],
    );
    assert!(root.path().join("config/registry.toml").is_file());
    assert!(root.path().join("state/auth-token").is_file());
    assert!(root.path().join("share").is_dir());
    assert!(!xdg.path().join("other").exists());
    // DROVER_STATE_DIR is the same override root.
    let env_root = short();
    run(&[("DROVER_STATE_DIR", env_root.path())], &[]);
    assert!(env_root.path().join("config/registry.toml").is_file());
}

#[test]
fn long_socket_path_gives_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let long = dir.path().join("x".repeat(120));
    let out = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["hub", "--state-dir"])
        .arg(dir.path())
        .args(["--herdr-session", "demo", "--socket"])
        .arg(hub_socket(&long))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("too long"));
}

#[test]
fn daemon_line_limit_is_per_line_not_per_connection() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    let dir = tempfile::tempdir().unwrap();
    let _h = start(dir.path(), "demo");
    let mut s = UnixStream::connect(hub_socket(dir.path())).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    // Send well over 1 MiB in total across many small requests on one connection.
    let mut line = String::new();
    for _ in 0..70_000 {
        s.write_all(b"{\"op\":\"overview\"}\n").unwrap();
        line.clear();
        r.read_line(&mut line).unwrap();
        assert!(line.contains("\"ok\":true"), "{line}");
    }
    // A single oversized line is rejected with an error.
    let big = format!("{{\"op\":\"{}\"}}\n", "x".repeat(1 << 20));
    s.write_all(big.as_bytes()).unwrap();
    line.clear();
    r.read_line(&mut line).unwrap();
    assert!(line.contains("exceeds"), "{line}");
}

#[test]
fn daemon_replies_after_client_half_closes() {
    let dir = tempfile::tempdir().unwrap();
    let _hub = start(dir.path(), "demo");
    let mut stream = std::os::unix::net::UnixStream::connect(hub_socket(dir.path())).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(b"{\"op\":\"panes\"}\n").unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(!reply.is_empty(), "hub closed without replying");
    assert_eq!(json(&reply)["ok"], true, "{reply}");
}

/// Create a project and workstream; return the workstream ID.
fn workstream(h: &Hub, cookie: &str) -> String {
    named_workstream(h, cookie, "P", "W")
}

/// Launch and poll until the run leaves `launching`.
fn launch(h: &Hub, cookie: &str, ws: &str, cwd: &str) -> (u16, serde_json::Value) {
    let host = format!("127.0.0.1:{}", h.port);
    let body = serde_json::json!({ "cwd": cwd }).to_string();
    let (st, _, b) = req(
        h.port,
        "POST",
        &format!("/api/workstreams/{ws}/runs"),
        &host,
        Some(cookie),
        Some(&body),
    );
    let mut v = json(&b);
    if st != 200 {
        return (st, v);
    }
    let id = v["run"]["id"].as_str().unwrap().to_string();
    assert_eq!(v["run"]["status"], "launching");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (_, _, b) = req(
            h.port,
            "GET",
            "/api/run-summaries/v1",
            &host,
            Some(cookie),
            None,
        );
        let runs = json(&b);
        let run = runs["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id.as_str())
            .unwrap()
            .clone();
        if run["status"] != "launching" {
            v["run"] = run;
            return (st, v);
        }
        assert!(Instant::now() < deadline, "launch never finished");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn fake_herdr_rejects_arguments_outside_the_agent_start_contract() {
    let expected = [
        (4, "bad.name", "invalid_agent_name"),
        (6, "unsupported", "invalid_agent_kind"),
        (8, "w1:p99", "pane_not_found"),
        (10, "2000", "invalid_agent_timeout"),
        (10, "300001", "invalid_agent_timeout"),
        (12, "argument\x7f", "invalid_agent_args"),
    ];
    for (index, changed, diagnostic) in expected {
        let mut args = [
            "--session",
            "demo",
            "agent",
            "start",
            "run_fixture",
            "--kind",
            "claude",
            "--pane",
            "w1:p9",
            "--timeout",
            "60000",
            "--",
            "valid argument",
        ];
        args[index] = changed;
        let mut command = Command::new(FAKE_HERDR);
        command
            .args(args)
            .env_remove("HERDR_SESSION")
            .env_remove("HERDR_SOCKET_PATH");
        let stderr = failed_start_stderr(&mut command, diagnostic);
        assert!(stderr.contains(diagnostic), "{stderr}");
    }
}

#[test]
fn a_launch_task_over_the_prompt_limit_is_refused_with_its_limit_named() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let cwd = dir.path().to_str().unwrap();
    let body =
        |count: usize| serde_json::json!({ "cwd": cwd, "prompt": "x".repeat(count) }).to_string();
    let (status, refused) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &body(16001),
    );
    assert_eq!(status, 400, "{refused}");
    assert_eq!(refused["error"], "task exceeds 16000 characters");
    // The limit itself is not an error of this kind.
    let (_, at_limit) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &body(16000),
    );
    assert_ne!(
        at_limit["error"], "task exceeds 16000 characters",
        "{at_limit}"
    );
}

#[test]
fn launch_records_a_durable_run_and_starts_claude() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    let mut h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let cwd = dir.path().to_str().unwrap();

    let (st, v) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(st, 200);
    let run = &v["run"];
    assert_eq!(run["status"], "running", "{run}");
    assert_eq!(run["cli"], "claude");
    assert_eq!(run["pane_id"], "w1:p9");
    assert_eq!(run["terminal_id"], "term_new");
    let id = run["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("run_"));

    // Herdr was asked to create a tab in the snapshot's workspace, then start
    // claude in that pane — nothing else.
    let calls = std::fs::read_to_string(&log).unwrap();
    // The run's workstream owns a workspace; the tab goes there, not into the
    // snapshot's first workspace.
    assert!(
        calls.contains("demo workspace create --cwd") && calls.contains("[drover:"),
        "{calls}"
    );
    assert!(
        calls.contains("demo tab create --workspace w2 --cwd"),
        "{calls}"
    );
    assert!(
        calls.contains(&format!(
            "agent start {id} --kind claude --pane w1:p9 --timeout 60000 --"
        )),
        "{calls}"
    );

    // The run and its ID survive a restart.
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h2 = start(dir.path(), "demo");
    let cookie2 = login(&h2);
    let host2 = format!("127.0.0.1:{}", h2.port);
    let (_, _, b) = req(
        h2.port,
        "GET",
        "/api/run-summaries/v1",
        &host2,
        Some(&cookie2),
        None,
    );
    let v = json(&b);
    assert_eq!(v["runs"][0]["id"], id.as_str());
    assert_eq!(v["runs"][0]["status"], "running");
    assert_eq!(v["runs"][0]["workstream_id"], ws.as_str());
}

#[test]
fn launch_refuses_bad_input_without_creating_a_run() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    for (w, cwd) in [
        (ws.as_str(), "relative/dir"),
        (ws.as_str(), "/definitely/not/here"),
        ("ws_missing", dir.path().to_str().unwrap()),
    ] {
        assert_eq!(launch(&h, &cookie, w, cwd).0, 400, "{w} {cwd}");
    }
    let host = format!("127.0.0.1:{}", h.port);
    let (_, _, b) = req(
        h.port,
        "GET",
        "/api/run-summaries/v1",
        &host,
        Some(&cookie),
        None,
    );
    assert!(json(&b)["runs"].as_array().unwrap().is_empty());
    // Unauthenticated launch is refused.
    let (st, _, _) = req(
        h.port,
        "POST",
        &format!("/api/workstreams/{ws}/runs"),
        &host,
        None,
        Some("{\"cwd\":\"/\"}"),
    );
    assert_eq!(st, 401);
}

#[test]
fn created_tabs_with_malformed_or_signal_lost_replies_remain_inspectable_without_starting_again() {
    let mut failures = Vec::new();
    for outcome in ["bad_output", "signal"] {
        let dir = tempfile::tempdir().unwrap();
        let panes = dir.path().join("panes.json");
        let log = dir.path().join("calls");
        write_pane_snapshot(&panes, launched_snapshot()).unwrap();
        let h = start_with(
            dir.path(),
            "demo",
            &[
                ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
                ("FAKE_HERDR_LOG", log.to_str().unwrap()),
                ("FAKE_HERDR_TAB_RESULT", outcome),
            ],
        );
        let cookie = login(&h);
        let ws = workstream(&h, &cookie);
        let (_, view) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
        if view["run"]["status"] != "unknown" || view["run"]["pane_id"] != "w1:p9" {
            failures.push(format!("local {outcome}: {}", view["run"]));
        }
        assert_eq!(count(&log, "tab create"), 1);
        assert_eq!(count(&log, "agent start"), 0);
        let r = remote(&[("FAKE_HERDR_TAB_RESULT", outcome)]);
        wait_host(&r.hub, &r.cookie, "connected", |h| {
            h["state"] == "connected"
        });
        let ws = workstream(&r.hub, &r.cookie);
        let (_, view) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
        let id = view["run"]["id"].as_str().unwrap();
        wait_until("remote tab creation settled", || {
            run_view(&r.hub, &r.cookie, id)["status"] != "launching"
        });
        let settled = run_view(&r.hub, &r.cookie, id);
        if settled["status"] == "unknown" {
            wait_until("recorded ambiguous tab outcome reconciled", || {
                run_view(&r.hub, &r.cookie, id)["detail"]
                    .as_str()
                    .unwrap()
                    .contains("tab creation has no confirmed result")
            });
        }
        let view = run_view(&r.hub, &r.cookie, id);
        if view["status"] != "unknown" || view["pane_id"] != "w1:p9" {
            failures.push(format!("remote {outcome}: {view}"));
        }
        assert_eq!(count(&r.spoke_log, "tab create"), 1);
        assert_eq!(count(&r.spoke_log, "agent start"), 0);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The label of every `tab create` the fake Herdr logged, in order.
fn created_tab_labels(log: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once("tab create").map(|(_, rest)| rest))
        .filter_map(|rest| rest.split_once(" --label ").map(|(_, label)| label))
        .filter_map(|label| {
            label
                .split_once(" --no-focus")
                .map(|(label, _)| label.to_string())
        })
        .collect()
}

#[test]
fn local_tabs_carry_the_friendly_run_name_and_two_same_cli_runs_stay_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let mut ids = Vec::new();
    for (cli, kind) in [
        ("claude", "review"),
        ("claude", "design"),
        ("codex", "review"),
        ("opencode", "research"),
    ] {
        let (st, v) = post(
            &h,
            &cookie,
            &format!("/api/workstreams/{ws}/runs"),
            &serde_json::json!({"cwd":dir.path(),"cli":cli,"agent_kind":kind}).to_string(),
        );
        assert_eq!(st, 200, "{v}");
        ids.push(v["run"]["id"].as_str().unwrap().to_string());
        let wanted = ids.len();
        wait_until("the tab to be created", || {
            count(&log, "tab create") == wanted
        });
    }
    let labels = created_tab_labels(&log);
    let names = ["Review 1", "Design 1", "Review 2", "Research 1"];
    assert_eq!(labels.len(), 4, "{labels:?}");
    for ((label, id), name) in labels.iter().zip(&ids).zip(names) {
        assert_eq!(label, &format!("{name} [{id}]"));
    }
    let unique: std::collections::BTreeSet<_> = labels.iter().collect();
    assert_eq!(unique.len(), 4, "every tab label is distinct: {labels:?}");
    // The hub recorded the label it used, for finding an unconfirmed create.
    let state = json(&std::fs::read_to_string(state_file(dir.path())).unwrap());
    let recorded = state["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["id"] == ids[0].as_str())
        .unwrap();
    assert_eq!(recorded["tab_label"], format!("Review 1 [{}]", ids[0]));
}

#[test]
fn a_failed_label_save_refuses_the_launch_before_any_tab_create() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let armed = dir.path().join("armed");
    let log = dir.path().join("calls");
    let hub_dir = dir.path().join("hub");
    let h = start_with(
        &hub_dir,
        "demo",
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_FAIL_TAB_LABEL_SAVE", armed.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    std::fs::write(&armed, "fail the tab label write").unwrap();
    let (st, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":dir.path(),"cli":"claude"}).to_string(),
    );
    assert_eq!(st, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("the refused launch to settle", || {
        run_view(&h, &cookie, &id)["status"] == "failed"
    });
    assert!(!armed.exists(), "the label write must actually fail");
    let run = run_view(&h, &cookie, &id);
    let detail = run["detail"].as_str().unwrap();
    assert!(
        detail.contains("could not be saved") && detail.contains("nothing was sent to Herdr"),
        "{detail}"
    );
    assert_eq!(count(&log, "tab create"), 0);
    assert_eq!(count(&log, "agent start"), 0);
    // The refused run keeps no label that was never durably recorded.
    let state = json(&std::fs::read_to_string(state_file(&hub_dir)).unwrap());
    let recorded = state["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id.as_str())
        .unwrap();
    assert!(recorded.get("tab_label").is_none(), "{recorded}");
}

#[test]
fn a_local_unknown_continuation_is_reconciled_by_its_recorded_label_after_a_rename() {
    let dir = tempfile::tempdir().unwrap();
    let hub_dir = dir.path().join("hub");
    let panes = dir.path().join("panes.json");
    std::fs::create_dir_all(&hub_dir).unwrap();
    let mut store = open_store(&hub_dir);
    let project = store.create_project("P").unwrap();
    let ws = store.create_workstream(&project.id, "W").unwrap();
    let settings = drover::workflow::EffectiveLaunch {
        agent_kind: Default::default(),
        workstream_id: ws.id.clone(),
        workflow_id: String::new(),
        workflow_revision: 0,
        workflow_name: "Direct".into(),
        host: "local".into(),
        cwd: dir.path().to_str().unwrap().into(),
        cli: "claude".into(),
        model: None,
        instructions: String::new(),
        prompt: String::new(),
        final_prompt: String::new(),
    };
    let old = store
        .create_run_with_launch(
            &ws.id,
            "claude",
            dir.path().to_str().unwrap(),
            "demo",
            Some(settings),
        )
        .unwrap();
    let old = store
        .update_run(&old.id, |r| {
            r.status = drover::state::RunStatus::Failed;
            r.no_herdr_launch_attempt = true;
        })
        .unwrap();
    let expected =
        drover::continuation::preview(&store.data, &old, drover::continuation::Action::LaunchAgain)
            .unwrap();
    let (new, _) = store.begin_continuation("req-again", &expected).unwrap();
    let recorded = format!("Original name [{}]", new.id);
    store
        .update_run(&new.id, |r| {
            r.status = drover::state::RunStatus::Unknown;
            r.agent_session = Some("sess-again".into());
            r.pane_id = None;
            r.terminal_id = None;
            // The tab was created under the name the run had then; the owner
            // renamed the run afterwards, and an earlier resume's label is stale.
            r.tab_label = Some(recorded.clone());
            r.custom_name = Some("Renamed after the create".into());
            r.resume_tab_label = Some(format!("Earlier [{}] resume req-old", r.id));
        })
        .unwrap();
    drop(store);
    write_pane_snapshot(
        &panes,
        serde_json::json!({"result":{
            "tabs":[
                {"tab_id":"w1:t8","label":format!("Earlier [{}] resume req-old", new.id)},
                {"tab_id":"w1:t9","label":recorded},
            ],
            "panes":[
                {"pane_id":"w1:p8","terminal_id":"term_old","workspace_id":"w1","tab_id":"w1:t8","agent":"claude","agent_session":{"value":"sess-old"}},
                {"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9","agent":"claude","agent_status":"idle","agent_session":{"value":"sess-again"}},
            ]}})
        .to_string(),
    )
    .unwrap();
    let h = start_with(
        &hub_dir,
        "demo",
        &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
    );
    let cookie = login(&h);
    let status = get(&h, &cookie, "/api/continuation-requests/req-again");
    assert_eq!(status["run"]["status"], "running", "{status}");
    assert_eq!(status["run"]["pane_id"], "w1:p9", "{status}");
    assert_eq!(status["run"]["terminal_id"], "term_new", "{status}");
}

/// Native resume is measured for Claude on macOS only.
#[cfg(target_os = "macos")]
#[test]
fn a_failed_resume_label_save_leaves_the_stopped_run_as_one_that_started() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let hub_dir = dir.path().join("hub");
    let log = dir.path().join("calls");
    let armed = dir.path().join("armed");
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, r#"{"result":{"panes":[]}}"#).unwrap();
    // A stopped Claude run whose native process is gone and whose executable
    // is intact, as the resume preview requires.
    let executable = dir.path().join("claude");
    std::fs::write(&executable, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    let meta = std::fs::metadata(&executable).unwrap();
    let mut dead = Command::new("true").spawn().unwrap();
    let dead_pid = dead.id();
    dead.wait().unwrap();
    let mut process = drover::process_identity::ProcessIdentity::current().unwrap();
    process.pid = dead_pid;
    process.executable = executable.to_str().unwrap().into();
    process.image = drover::process_identity::ImageIdentity {
        device: meta.dev(),
        inode: meta.ino(),
        address: 0,
        modified: [meta.mtime(), meta.mtime_nsec()],
        changed: [meta.ctime(), meta.ctime_nsec()],
        size: meta.len(),
    };
    let session = "123e4567-e89b-12d3-a456-426614174000";
    let id = {
        std::fs::create_dir_all(&hub_dir).unwrap();
        let mut store = open_store(&hub_dir);
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let settings = drover::workflow::EffectiveLaunch {
            agent_kind: Default::default(),
            workstream_id: ws.id.clone(),
            workflow_id: String::new(),
            workflow_revision: 0,
            workflow_name: "Direct".into(),
            host: "local".into(),
            cwd: dir.path().to_str().unwrap().into(),
            cli: "claude".into(),
            model: None,
            instructions: String::new(),
            prompt: String::new(),
            final_prompt: String::new(),
        };
        let run = store
            .create_run_with_launch(
                &ws.id,
                "claude",
                dir.path().to_str().unwrap(),
                "demo",
                Some(settings),
            )
            .unwrap();
        let identity = drover::run_controls::Identity {
            host: run.host.clone(),
            spoke_id: run.spoke_id.clone(),
            target: run.herdr_target.clone(),
            pane_id: Some("w1:p1".into()),
            terminal_id: Some("term_a".into()),
            conversation: Some(session.into()),
            cli: "claude".into(),
            cli_version: "2.1.336 (Claude Code)".into(),
            process: Some(process),
        };
        store
            .update_run(&run.id, |r| {
                r.status = drover::state::RunStatus::Running;
                r.pane_id = Some("w1:p1".into());
                r.terminal_id = Some("term_a".into());
                r.agent_session = Some(session.into());
                r.exited_ms = Some(1);
                r.native_session = Some(drover::continuation::NativeSession { identity });
                r.tab_label = Some(format!("Launch tab [{}]", r.id));
                r.resume_tab_label = Some(format!("Launch tab [{}] resume req-old", r.id));
            })
            .unwrap();
        run.id
    };
    let shim = filesystem_fault_shim(dir.path());
    let h = start_with(
        &hub_dir,
        "demo",
        &[
            ("DYLD_INSERT_LIBRARIES", shim.to_str().unwrap()),
            ("TEST_FAIL_TAB_LABEL_SAVE", armed.to_str().unwrap()),
            ("TEST_FAIL_TAB_LABEL_NEEDLE", " resume req-new\""),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (st, preview) = post(
        &h,
        &cookie,
        &format!("/api/runs/{id}/continuations/preview"),
        r#"{"action":"resume"}"#,
    );
    assert_eq!(st, 200, "{preview}");
    let preview = preview["continuation_preview"].clone();
    assert_eq!(preview["action"], "resume", "{preview}");
    std::fs::write(&armed, "fail the resume label write").unwrap();
    let (st, v) = post(
        &h,
        &cookie,
        "/api/continuation-requests",
        &serde_json::json!({"request_id":"req-new","expected":preview}).to_string(),
    );
    assert_eq!(st, 200, "{v}");
    // A refused resume is recorded Failed, then the stopped run is restored.
    wait_until("the refused resume to settle", || {
        let state = json(&std::fs::read_to_string(state_file(&hub_dir)).unwrap());
        !armed.exists()
            && state["runs"][0]["status"] == "running"
            && state["runs"][0]["detail"]
                .as_str()
                .is_some_and(|d| d.contains("could not be saved"))
    });
    let state = json(&std::fs::read_to_string(state_file(&hub_dir)).unwrap());
    let run = &state["runs"][0];
    let stored: drover::state::Run = serde_json::from_value(run.clone()).unwrap();
    // The refused resume does not prove the agent never started: its earlier
    // conversation did run, so the run must not carry the never-started proof,
    // not even for a later failure.
    assert!(!stored.no_herdr_launch_attempt, "{run}");
    let mut failed = stored.clone();
    failed.status = drover::state::RunStatus::Failed;
    assert!(!failed.proven_never_started(), "{run}");
    assert_eq!(run["tab_label"], format!("Launch tab [{id}]"), "{run}");
    assert_eq!(
        run["resume_tab_label"],
        format!("Launch tab [{id}] resume req-old"),
        "{run}"
    );
    assert_eq!(count(&log, "tab create"), 0);
    assert_eq!(count(&log, "agent start"), 0);
    assert_eq!(count(&log, "agent resume"), 0);
}

#[test]
fn remote_tabs_carry_the_friendly_run_name_and_a_rename_leaves_them_alone() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "connected", |h| {
        h["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let mut ids = Vec::new();
    for kind in ["review", "design"] {
        let (st, v) = post(
            &r.hub,
            &r.cookie,
            &format!("/api/workstreams/{ws}/runs"),
            &serde_json::json!({"cwd":"/tmp","host":"linux","agent_kind":kind}).to_string(),
        );
        assert_eq!(st, 200, "{v}");
        ids.push(v["run"]["id"].as_str().unwrap().to_string());
        let wanted = ids.len();
        wait_until("the remote tab to be created", || {
            count(&r.spoke_log, "tab create") == wanted
        });
    }
    let labels = created_tab_labels(&r.spoke_log);
    assert_eq!(
        labels,
        vec![
            format!("Review 1 [{}]", ids[0]),
            format!("Design 1 [{}]", ids[1])
        ]
    );
    // A later rename is a Drover-only edit: it sends nothing to Herdr, so no
    // other tab (this run's own included) is touched.
    let before = count(&r.spoke_log, "tab ");
    let (st, _) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/runs/{}/name", ids[0]),
        r#"{"agent_kind":"review","custom_name":"Security audit"}"#,
    );
    assert_eq!(st, 200);
    assert_eq!(
        run_view(&r.hub, &r.cookie, &ids[0])["custom_name"],
        "Security audit"
    );
    assert_eq!(count(&r.spoke_log, "tab "), before);
    assert_eq!(count(&r.spoke_log, "rename"), 0);
}

#[test]
fn remote_tab_reconciliation_uses_the_recorded_run_cli_label() {
    // A run launched before the label was recorded has none, and is looked up
    // by its original `<cli> <run id>` label.
    let mut r = remote(&[("FAKE_HERDR_TAB_RESULT", "bad_output")]);
    wait_host(&r.hub, &r.cookie, "remote host connected", |host| {
        host["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (_, response) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = response["run"]["id"].as_str().unwrap();
    wait_until("ambiguous tab recorded", || {
        run_view(&r.hub, &r.cookie, id)["status"] == "unknown"
    });
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();

    // Seed an existing non-Claude run without expanding supported remote launches.
    let hub_dir = r._dir.path().join("hub");
    let mut store = open_store(&hub_dir);
    store
        .update_run(id, |run| {
            run.cli = "codex".into();
            run.tab_label = None;
            run.pane_id = None;
            run.terminal_id = None;
            run.detail = "Awaiting reconciler".into();
        })
        .unwrap();
    drop(store);
    let mut panes = json(&std::fs::read_to_string(&r.panes).unwrap());
    panes["tabs"][0]["label"] = serde_json::json!(format!("codex {id}"));
    write_pane_snapshot(&r.panes, panes.to_string()).unwrap();

    r.hub = start_remote_hub(&hub_dir, &r.spoke, &[]);
    r.cookie = login(&r.hub);
    wait_until("tab outcome reconciled after restart", || {
        run_view(&r.hub, &r.cookie, id)["detail"] != "Awaiting reconciler"
    });
    let run = run_view(&r.hub, &r.cookie, id);
    assert_eq!(run["pane_id"], "w1:p9", "{run}");
    assert_eq!(count(&r.spoke_log, "agent start"), 0);
}

#[test]
fn remote_tab_reconciliation_uses_the_recorded_label_after_the_run_is_renamed() {
    let mut r = remote(&[("FAKE_HERDR_TAB_RESULT", "bad_output")]);
    wait_host(&r.hub, &r.cookie, "remote host connected", |host| {
        host["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (_, response) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = response["run"]["id"].as_str().unwrap();
    wait_until("ambiguous tab recorded", || {
        run_view(&r.hub, &r.cookie, id)["status"] == "unknown"
    });
    let (st, _) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/runs/{id}/name"),
        r#"{"agent_kind":"none","custom_name":"Renamed after launch"}"#,
    );
    assert_eq!(st, 200);
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();

    let hub_dir = r._dir.path().join("hub");
    let mut store = open_store(&hub_dir);
    let recorded = store
        .data
        .runs
        .iter()
        .find(|run| run.id == id)
        .unwrap()
        .tab_label
        .clone()
        .expect("the launch recorded its tab label");
    assert!(recorded.starts_with("Agent 1 ["), "{recorded}");
    store
        .update_run(id, |run| {
            run.pane_id = None;
            run.terminal_id = None;
            run.detail = "Awaiting reconciler".into();
        })
        .unwrap();
    drop(store);
    let mut panes = json(&std::fs::read_to_string(&r.panes).unwrap());
    panes["tabs"][0]["label"] = serde_json::json!(recorded);
    write_pane_snapshot(&r.panes, panes.to_string()).unwrap();

    r.hub = start_remote_hub(&hub_dir, &r.spoke, &[]);
    r.cookie = login(&r.hub);
    wait_until("tab outcome reconciled after restart", || {
        run_view(&r.hub, &r.cookie, id)["detail"] != "Awaiting reconciler"
    });
    let run = run_view(&r.hub, &r.cookie, id);
    assert_eq!(run["pane_id"], "w1:p9", "{run}");
    assert_eq!(count(&r.spoke_log, "agent start"), 0);
}

#[test]
fn remote_tab_reconciliation_of_a_resume_uses_the_recorded_resume_label() {
    let mut r = remote(&[("FAKE_HERDR_TAB_RESULT", "bad_output")]);
    wait_host(&r.hub, &r.cookie, "remote host connected", |host| {
        host["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (_, response) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = response["run"]["id"].as_str().unwrap();
    wait_until("ambiguous tab recorded", || {
        run_view(&r.hub, &r.cookie, id)["status"] == "unknown"
    });
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();

    // The latest create was a resume: its tab carries the resume label, not the
    // launch label, and only that one is in Herdr.
    let hub_dir = r._dir.path().join("hub");
    let mut store = open_store(&hub_dir);
    let before = store
        .data
        .runs
        .iter()
        .find(|run| run.id == id)
        .unwrap()
        .clone();
    let launch_label = before
        .tab_label
        .clone()
        .expect("the launch recorded its label");
    let resume_label = format!("{launch_label} resume req-resume");
    let attempt: drover::continuation::Attempt = serde_json::from_value(serde_json::json!({
        "request_id": "req-resume",
        "preview": {
            "action": "resume",
            "run_id": id,
            "settings": before.launch.clone().unwrap(),
            "target": before.herdr_target.clone().unwrap(),
            "spoke_id": null,
            "exited_ms": null,
            "native_session": null,
            "method": ""
        },
        "result_run_id": id,
        "at_ms": 1,
        "previous_pane": null,
        "previous_terminal": null,
        "previous_completed_ms": null,
        "previous_reported_status": null,
        "previous_reported_ms": null
    }))
    .unwrap();
    store
        .update_run(id, |run| {
            run.continuations.push(attempt);
            run.resume_tab_label = Some(resume_label.clone());
            run.pane_id = None;
            run.terminal_id = None;
            run.detail = "Awaiting reconciler".into();
        })
        .unwrap();
    drop(store);
    let mut panes = json(&std::fs::read_to_string(&r.panes).unwrap());
    panes["tabs"][0]["label"] = serde_json::json!(resume_label);
    write_pane_snapshot(&r.panes, panes.to_string()).unwrap();

    r.hub = start_remote_hub(&hub_dir, &r.spoke, &[]);
    r.cookie = login(&r.hub);
    wait_until("tab outcome reconciled after restart", || {
        run_view(&r.hub, &r.cookie, id)["detail"] != "Awaiting reconciler"
    });
    let run = run_view(&r.hub, &r.cookie, id);
    assert_eq!(run["pane_id"], "w1:p9", "{run}");
    assert_eq!(count(&r.spoke_log, "agent start"), 0);
}

#[test]
fn confirmed_failure_and_unknown_outcome_are_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let no_tab = dir.path().join("no-tab");
    std::fs::create_dir(&no_tab).unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, no_tab.to_str().unwrap());
    assert_eq!(v["run"]["status"], "failed");
    assert!(v["run"]["detail"]
        .as_str()
        .unwrap()
        .contains("no such workspace"));
    drop(h);

    let dir2 = tempfile::tempdir().unwrap();
    let h = start_with(dir2.path(), "demo", &[("FAKE_HERDR_NOT_READY", "1")]);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir2.path().to_str().unwrap());
    assert_eq!(v["run"]["status"], "unknown");
    assert!(v["run"]["detail"]
        .as_str()
        .unwrap()
        .contains("Launch outcome unknown"));
    assert_eq!(
        v["run"]["pane_id"], "w1:p9",
        "the pane is kept so the owner can inspect it"
    );
}

#[test]
fn unavailable_herdr_fails_the_launch_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "ghost");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(v["run"]["status"], "failed");
    assert!(v["run"]["detail"]
        .as_str()
        .unwrap()
        .contains("no running herdr server"));
}

fn post(h: &Hub, cookie: &str, path: &str, body: &str) -> (u16, serde_json::Value) {
    let host = format!("127.0.0.1:{}", h.port);
    let (st, _, b) = req(h.port, "POST", path, &host, Some(cookie), Some(body));
    (st, json(&b))
}

fn run_view(h: &Hub, cookie: &str, id: &str) -> serde_json::Value {
    get(h, cookie, &format!("/api/runs/{id}/detail/v1"))["run"].clone()
}

/// Snapshot with one Claude pane whose terminal and session are chosen by the caller.
fn snapshot(terminal: &str, session: &str, agent: &str) -> String {
    format!(
        r#"{{"result":{{"panes":[{{"pane_id":"w1:p1","terminal_id":"{terminal}","workspace_id":"w1","tab_id":"w1:t1","agent_status":"idle","agent":"{agent}","agent_session":{{"value":"{session}"}},"cwd":"/work"}},{{"pane_id":"w1:p2","terminal_id":"term_b","workspace_id":"w1","tab_id":"w1:t1"}}]}}}}"#
    )
}

#[test]
fn adopt_tracks_a_running_pane_and_refuses_actions_once_it_is_reused() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, snapshot("term_a", "sess-1", "claude")).unwrap();
    let mut h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let adopt = |pane: &str| {
        post(
            &h,
            &cookie,
            &format!("/api/workstreams/{ws}/adopt"),
            &format!(r#"{{"pane_id":"{pane}"}}"#),
        )
    };

    // Refusals create no run.
    assert_eq!(adopt("w1:p2").0, 400); // no agent
    assert_eq!(adopt("w1:nope").0, 400); // no such pane
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/workstreams/ws_nope/adopt",
            r#"{"pane_id":"w1:p1"}"#
        )
        .0,
        400
    );

    let (st, v) = adopt("w1:p1");
    assert_eq!(st, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    assert_eq!(v["run"]["status"], "running");
    assert_eq!(v["run"]["adopted"], true);
    assert_eq!(v["run"]["terminal_id"], "term_a");
    assert_eq!(v["run"]["workstream_id"], ws.as_str());

    // The same live pane cannot be adopted twice.
    let (st, v) = adopt("w1:p1");
    assert_eq!(st, 400);
    assert!(
        v["error"].as_str().unwrap().contains("already tracked"),
        "{v}"
    );

    // Verified: controls are offered and focus reaches Herdr.
    let rv = run_view(&h, &cookie, &id);
    assert_eq!(rv["verification"]["state"], "verified");
    assert_eq!(rv["verification"]["controls"], serde_json::json!(["focus"]));
    assert_eq!(
        post(&h, &cookie, &format!("/api/runs/{id}/focus"), "").0,
        200
    );
    assert!(std::fs::read_to_string(&log)
        .unwrap()
        .contains("demo agent focus w1:p1"));

    // The run and its identity survive a hub restart.
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h2 = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie2 = login(&h2);
    let rv = run_view(&h2, &cookie2, &id);
    assert_eq!(rv["adopted"], true);
    assert_eq!(rv["verification"]["state"], "verified");

    // Same pane ID, new terminal: reused. No controls, and focus is refused
    // without reaching Herdr.
    let mut other = json(&snapshot("term_other", "sess-1", "claude"));
    other["result"]["panes"][0]["agent_status"] = serde_json::json!("blocked");
    write_pane_snapshot(&panes, other.to_string()).unwrap();
    let before = std::fs::read_to_string(&log)
        .unwrap()
        .matches("agent focus")
        .count();
    let rv = run_view(&h2, &cookie2, &id);
    assert_eq!(rv["verification"]["state"], "reused");
    assert_eq!(
        rv["native_blocked"], false,
        "a reused pane is not this run’s native request"
    );
    assert_eq!(rv["verification"]["controls"], serde_json::json!([]));
    let (st, v) = post(&h2, &cookie2, &format!("/api/runs/{id}/focus"), "");
    assert_eq!(st, 400);
    assert!(v["error"].as_str().unwrap().contains("refused"), "{v}");

    // Same terminal and CLI but a different agent conversation: still reused
    // with no controls, but focusable (ADR 0006). Showing a pane sends no input.
    write_pane_snapshot(&panes, snapshot("term_a", "sess-2", "claude")).unwrap();
    let rv = run_view(&h2, &cookie2, &id);
    assert_eq!(rv["verification"]["state"], "reused");
    assert_eq!(rv["verification"]["controls"], serde_json::json!([]));
    assert_eq!(
        post(&h2, &cookie2, &format!("/api/runs/{id}/focus"), "").0,
        200
    );

    // The agent left the pane: unverified. The pane vanished: gone.
    write_pane_snapshot(&panes, snapshot("term_a", "sess-1", "codex")).unwrap();
    assert_eq!(
        run_view(&h2, &cookie2, &id)["verification"]["state"],
        "unverified"
    );
    write_pane_snapshot(&panes, r#"{"result":{"panes":[]}}"#).unwrap();
    assert_eq!(
        run_view(&h2, &cookie2, &id)["verification"]["state"],
        "gone"
    );
    assert_eq!(
        post(&h2, &cookie2, &format!("/api/runs/{id}/focus"), "").0,
        400
    );
    let after = std::fs::read_to_string(&log)
        .unwrap()
        .matches("agent focus")
        .count();
    assert_eq!(
        before + 1,
        after,
        "only the focusable same-terminal pane reaches Herdr; refused focuses must not"
    );

    // Once the old pane is reused, the new occupant can be adopted as its own run.
    write_pane_snapshot(&panes, snapshot("term_other", "sess-9", "claude")).unwrap();
    let ws2 = format!("/api/workstreams/{ws}/adopt");
    let (st, v) = post(&h2, &cookie2, &ws2, r#"{"pane_id":"w1:p1"}"#);
    assert_eq!(st, 200, "{v}");
    assert_ne!(v["run"]["id"], id.as_str());
}

#[test]
fn adopt_refuses_a_non_claude_agent() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, snapshot("term_a", "s", "codex")).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (st, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/adopt"),
        r#"{"pane_id":"w1:p1"}"#,
    );
    assert_eq!(st, 400);
    assert!(
        v["error"].as_str().unwrap().contains("only Claude Code"),
        "{v}"
    );
}

#[test]
fn late_mcp_cancel_preserves_answer_acknowledgment() {
    use std::os::unix::net::UnixListener;
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = hub_socket(dir.path());
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let accept = || {
        let mut peer = None;
        wait_until("MCP daemon connection", || match listener.accept() {
            Ok((stream, _)) => {
                peer = Some(stream);
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => false,
            Err(error) => panic!("accept failed: {error}"),
        });
        std::io::BufReader::new(peer.unwrap())
    };
    let mut bridge = McpClient::from_command(
        env!("CARGO_BIN_EXE_drover"),
        &[
            "mcp".into(),
            "--socket".into(),
            socket.to_str().unwrap().into(),
            "--run".into(),
            "test".into(),
        ],
    );
    let id = bridge.tool_send("drover_get_answer", serde_json::json!({"question_id":"q"}));
    let mut wait = accept();
    let request = json(&read_line_with_timeout(&mut wait, Duration::from_secs(2)).unwrap());
    assert_eq!(request["op"], "wait_answer");
    writeln!(wait.get_mut(), "{}", serde_json::json!({
        "ok":true,
        "question":{"id":"q","run_id":"test","text":"Ready?","status":"answer_saved","answer":"Yes","asked_ms":1},
    })).unwrap();
    assert_eq!(bridge.recv()["id"], id);

    let mut ack = accept();
    let request = json(&read_line_with_timeout(&mut ack, Duration::from_secs(2)).unwrap());
    assert_eq!(request["op"], "ack_delivery");
    writeln!(
        bridge.child.stdin.as_mut().unwrap(),
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id}
        })
    )
    .unwrap();
    let ping = bridge.send("ping", serde_json::json!({}));
    assert_eq!(bridge.recv()["id"], ping);
    let held = read_line_with_timeout(&mut ack, Duration::from_millis(250));
    assert!(
        matches!(&held, Err(error) if error.kind() == std::io::ErrorKind::TimedOut),
        "late cancellation dropped the acknowledgment connection: {held:?}"
    );
    writeln!(ack.get_mut(), "{{\"ok\":true}}").unwrap();
}

#[test]
fn mcp_stdio_drains_requests_after_eof() {
    let mut bridge = McpClient::from_command(
        env!("CARGO_BIN_EXE_drover"),
        &[
            "mcp".into(),
            "--socket".into(),
            "/nonexistent-drover-test.sock".into(),
            "--run".into(),
            "test".into(),
        ],
    );
    let ids: std::collections::HashSet<_> = (0..16)
        .map(|_| bridge.send("ping", serde_json::json!({})))
        .collect();
    drop(bridge.child.stdin.take());
    let replies: std::collections::HashSet<_> = (0..ids.len())
        .map(|_| bridge.recv()["id"].as_u64().unwrap())
        .collect();
    assert_eq!(replies, ids);
    wait_until("MCP exit after draining", || {
        bridge.child.try_wait().unwrap().is_some()
    });
    assert!(bridge.child.try_wait().unwrap().unwrap().success());
}

#[test]
fn mcp_stdio_answers_after_a_non_utf8_line() {
    let mut bridge = McpClient::from_command(
        env!("CARGO_BIN_EXE_drover"),
        &[
            "mcp".into(),
            "--socket".into(),
            "/nonexistent-drover-test.sock".into(),
            "--run".into(),
            "test".into(),
        ],
    );
    bridge
        .child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&[0xff, b'\n'])
        .unwrap();
    let reply = bridge.recv();
    assert_eq!(reply["error"]["code"], -32700, "{reply}");
    let id = bridge.send("ping", serde_json::json!({}));
    assert_eq!(bridge.recv()["id"], id);
}

/// A stdio MCP client speaking to `drover mcp` as the config's command line.
struct McpClient {
    child: Child,
    out: std::io::BufReader<std::process::ChildStdout>,
    next: u64,
}

impl Drop for McpClient {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

impl McpClient {
    /// Start the exact command the run's MCP config names.
    fn from_config(path: &str) -> Self {
        let cfg = json(&std::fs::read_to_string(path).unwrap());
        let s = &cfg["mcpServers"]["drover"];
        Self::from_command(
            s["command"].as_str().unwrap(),
            &s["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap().to_owned())
                .collect::<Vec<_>>(),
        )
    }
    fn from_command(command: &str, args: &[String]) -> Self {
        let mut child = Command::new(command)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = std::io::BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            out,
            next: 1,
        }
    }

    fn send(&mut self, method: &str, params: serde_json::Value) -> u64 {
        let id = self.next;
        self.next += 1;
        let msg = serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let w = self.child.stdin.as_mut().unwrap();
        writeln!(w, "{msg}").unwrap();
        id
    }

    fn recv(&mut self) -> serde_json::Value {
        let line = read_line_with_timeout(&mut self.out, Duration::from_secs(30)).unwrap();
        json(&line)
    }

    fn worker_context(&mut self) -> serde_json::Value {
        let id = self.send(
            "initialize",
            serde_json::json!({"protocolVersion":"2025-06-18","capabilities":{}}),
        );
        let reply = self.recv();
        assert_eq!(reply["id"], id);
        let instructions = reply["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("drover_ask_question"));
        let text = instructions
            .split_once("Drover dispatched-worker context: ")
            .unwrap()
            .1;
        let context = text.split_once(". Adopt this existing claim").unwrap().0;
        serde_json::from_str(context).unwrap()
    }

    fn tool_send(&mut self, name: &str, args: serde_json::Value) -> u64 {
        self.send(
            "tools/call",
            serde_json::json!({"name": name, "arguments": args}),
        )
    }

    fn tool(&mut self, name: &str, args: serde_json::Value) -> (bool, String) {
        let id = self.tool_send(name, args);
        let r = self.recv();
        assert_eq!(r["id"], id);
        (
            r["result"]["isError"].as_bool().unwrap(),
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_string(),
        )
    }
}

fn questions(h: &Hub, cookie: &str) -> serde_json::Value {
    let host = format!("127.0.0.1:{}", h.port);
    json(&req(h.port, "GET", "/api/questions", &host, Some(cookie), None).2)["questions"].clone()
}

fn wait_for_question(h: &Hub, cookie: &str) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(q) = questions(h, cookie).as_array().unwrap().first() {
            return q.clone();
        }
        assert!(Instant::now() < deadline, "question never arrived");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn launch_gives_the_agent_a_run_scoped_mcp_server_and_a_question_is_answered() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run_id = v["run"]["id"].as_str().unwrap().to_string();
    assert_eq!(v["run"]["status"], "running");

    // The agent is started with this run's MCP config, pre-approving only Drover's tools.
    let calls = std::fs::read_to_string(&log).unwrap();
    let cfg_path = dir.path().canonicalize().unwrap().join("state/mcp");
    let cfg = cfg_path.join(format!("{run_id}.json"));
    assert!(
        calls.contains(&format!("--mcp-config {}", cfg.display())),
        "{calls}"
    );
    assert!(calls.contains("--allowedTools mcp__drover"), "{calls}");

    let mut mcp = McpClient::from_config(cfg.to_str().unwrap());
    mcp.send(
        "initialize",
        serde_json::json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}),
    );
    let init = mcp.recv();
    assert_eq!(init["result"]["serverInfo"]["name"], "drover");
    writeln!(
        mcp.child.stdin.as_mut().unwrap(),
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .unwrap();
    mcp.send("tools/list", serde_json::json!({}));
    let names: Vec<_> = mcp.recv()["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        [
            "drover_report_push",
            "drover_report_artifact",
            "drover_report_status",
            "drover_ask_question",
            "drover_ask_question_batch",
            "drover_get_question_batch",
            "drover_get_answer"
        ]
    );

    // Status shows on the run.
    let (err, _) = mcp.tool(
        "drover_report_status",
        serde_json::json!({"message":"Reading the repo"}),
    );
    assert!(!err);
    assert_eq!(
        run_view(&h, &cookie, &run_id)["reported_status"],
        "Reading the repo"
    );

    // A live wait: the question appears, the owner answers, the call returns.
    let id = mcp.tool_send(
        "drover_ask_question",
        serde_json::json!({"question":"Which database?","choices":["sqlite","postgres"]}),
    );
    let q = wait_for_question(&h, &cookie);
    assert_eq!(q["status"], "waiting");
    assert_eq!(q["run_id"], run_id.as_str());
    let qid = q["id"].as_str().unwrap().to_string();
    let host = format!("127.0.0.1:{}", h.port);
    let path = format!("/api/questions/{qid}/answer");
    // An answer outside the choices is refused and the question stays open.
    let (st, _, _) = req(
        h.port,
        "POST",
        &path,
        &host,
        Some(&cookie),
        Some(r#"{"answer":"mongo"}"#),
    );
    assert_eq!(st, 400);
    assert_eq!(questions(&h, &cookie)[0]["status"], "waiting");
    let (st, _, _) = req(
        h.port,
        "POST",
        &path,
        &host,
        Some(&cookie),
        Some(r#"{"answer":"postgres"}"#),
    );
    assert_eq!(st, 200);
    let r = mcp.recv();
    assert_eq!(r["id"], id);
    let text = r["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("postgres") && text.contains(&qid), "{text}");
    // Delivery is confirmed once the result went out.
    let deadline = Instant::now() + Duration::from_secs(10);
    while questions(&h, &cookie)[0]["status"] != "delivered" {
        assert!(Instant::now() < deadline, "never delivered");
        std::thread::sleep(Duration::from_millis(50));
    }
    // A repeated submission returns the existing status and keeps the first answer.
    let (st, _, b) = req(
        h.port,
        "POST",
        &path,
        &host,
        Some(&cookie),
        Some(r#"{"answer":"sqlite"}"#),
    );
    assert_eq!(st, 200);
    assert_eq!(json(&b)["question"]["answer"], "postgres");
    assert_eq!(json(&b)["question"]["status"], "delivered");
}

#[test]
fn an_answer_saved_after_the_live_wait_ends_is_retrieved_by_question_id() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run_id = v["run"]["id"].as_str().unwrap().to_string();
    let cfg = dir
        .path()
        .canonicalize()
        .unwrap()
        .join(format!("state/mcp/{run_id}.json"));
    let mut mcp = McpClient::from_config(cfg.to_str().unwrap());

    // The live wait ends with no answer; the question stays open.
    let (err, text) = mcp.tool(
        "drover_ask_question",
        serde_json::json!({"question":"Ship it?","wait_seconds":1}),
    );
    assert!(!err);
    assert!(text.contains("No answer yet"), "{text}");
    let q = wait_for_question(&h, &cookie);
    assert_eq!(q["status"], "waiting");
    let qid = q["id"].as_str().unwrap().to_string();
    let (_, text) = mcp.tool("drover_get_answer", serde_json::json!({"question_id": qid}));
    assert!(text.contains("No answer yet"), "{text}");

    // The owner answers later: saved, not yet delivered.
    let host = format!("127.0.0.1:{}", h.port);
    let (st, _, _) = req(
        h.port,
        "POST",
        &format!("/api/questions/{qid}/answer"),
        &host,
        Some(&cookie),
        Some(r#"{"answer":"yes, ship"}"#),
    );
    assert_eq!(st, 200);
    assert_eq!(questions(&h, &cookie)[0]["status"], "answer_saved");

    // The saved answer survives a hub restart and is retrieved by ID, from a
    // new bridge (a new agent process in the same run).
    drop(mcp);
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h2 = start(dir.path(), "demo");
    let cookie2 = login(&h2);
    assert_eq!(questions(&h2, &cookie2)[0]["status"], "answer_saved");
    let mut mcp = McpClient::from_config(cfg.to_str().unwrap());
    let (err, text) = mcp.tool("drover_get_answer", serde_json::json!({"question_id": qid}));
    assert!(!err && text.contains("yes, ship"), "{text}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while questions(&h2, &cookie2)[0]["status"] != "delivered" {
        assert!(Instant::now() < deadline, "never delivered");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Another run cannot read this run's question.
    let (_, v2) = launch(&h2, &cookie2, &ws, dir.path().to_str().unwrap());
    let other = v2["run"]["id"].as_str().unwrap();
    let cfg2 = dir
        .path()
        .canonicalize()
        .unwrap()
        .join(format!("state/mcp/{other}.json"));
    let mut mcp2 = McpClient::from_config(cfg2.to_str().unwrap());
    let (err, text) = mcp2.tool("drover_get_answer", serde_json::json!({"question_id": qid}));
    assert!(err && text.contains("has no question"), "{text}");
}

#[test]
fn launch_preserves_trailing_spaces_in_an_absolute_checkout_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("checkout")).unwrap();
    let checkout = dir.path().join("checkout ");
    std::fs::create_dir(&checkout).unwrap();
    let log = dir.path().join("calls");
    let hub = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&hub);
    let ws = workstream(&hub, &cookie);
    let cwd = checkout.to_str().unwrap();
    let (status, response) = launch(&hub, &cookie, &ws, cwd);
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["run"]["cwd"], cwd);
    wait_until("Herdr launch using the exact path", || {
        count(
            &log,
            &format!("tab create --workspace w2 --cwd {cwd} --label"),
        ) == 1
    });
}

#[test]
fn fallback_tab_directory_is_rejected_before_agent_start() {
    let dir = tempfile::tempdir().unwrap();
    let intended = dir.path().join("checkout");
    let wrong = dir.path().join("fallback");
    std::fs::create_dir(&intended).unwrap();
    std::fs::create_dir(&wrong).unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_TAB_CWD", wrong.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, response) = launch(&h, &cookie, &ws, intended.to_str().unwrap());
    let id = response["run"]["id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let run = run_view(&h, &cookie, id);
        if run["status"] != "launching" {
            assert_eq!(run["status"], "failed", "{run}");
            assert!(
                run["detail"].as_str().unwrap().contains("fallback"),
                "{run}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "{run}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(count(&log, "agent start"), 0);
    assert_eq!(count(&log, "tab close w1:t9"), 1);
}

#[test]
fn busy_shell_refusal_marks_the_run_failed() {
    let dir = tempfile::tempdir().unwrap();
    let h = start_with(dir.path(), "demo", &[("FAKE_HERDR_PANE_BUSY", "1")]);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let run = run_view(&h, &cookie, id);
        if run["status"] != "launching" {
            assert_eq!(run["status"], "failed", "{run}");
            assert!(run["detail"]
                .as_str()
                .unwrap()
                .contains("not an available shell"));
            break;
        }
        assert!(Instant::now() < deadline, "{run}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn line_limit_refusal_settles(h: &Hub, cookie: &str, id: &str) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let run = run_view(h, cookie, id);
        if run["status"] != "launching" {
            return run;
        }
        assert!(Instant::now() < deadline, "{run}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn line_limit_refusal_marks_failed_and_offers_launch_again() {
    let dir = tempfile::tempdir().unwrap();
    let h = start_with(dir.path(), "demo", &[("FAKE_HERDR_LINE_LIMIT", "1")]);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let run = line_limit_refusal_settles(&h, &cookie, id);
    assert_eq!(run["status"], "failed", "{run}");
    assert!(
        run["detail"].as_str().unwrap().contains("canonical mode"),
        "{run}"
    );
    assert!(
        !run["detail"]
            .as_str()
            .unwrap()
            .contains("Launch outcome unknown"),
        "{run}"
    );
    let continuations = get(&h, &cookie, &format!("/api/runs/{id}/continuations"));
    assert_eq!(
        continuations["continuation"]["launch_again"]["enabled"], true,
        "{continuations}"
    );
}

#[test]
fn an_agent_started_in_the_leftover_tab_blocks_archive_after_a_line_limit_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes.json");
    let idle = r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9"}]}}"#;
    write_pane_snapshot(&panes, idle).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LINE_LIMIT", "1"),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let run = line_limit_refusal_settles(&h, &cookie, id);
    assert_eq!(run["status"], "failed", "{run}");
    // The tab shows no agent: Launch again stays offered.
    let continuations = get(&h, &cookie, &format!("/api/runs/{id}/continuations"));
    assert_eq!(
        continuations["continuation"]["launch_again"]["enabled"], true,
        "{continuations}"
    );
    // Someone starts an agent in the leftover idle shell.
    write_pane_snapshot(
        &panes,
        r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9","agent":"claude","agent_status":"working","agent_session":{"value":"other"}}]}}"#,
    )
    .unwrap();
    let continuations = get(&h, &cookie, &format!("/api/runs/{id}/continuations"));
    assert_eq!(
        continuations["continuation"]["launch_again"]["enabled"], false,
        "{continuations}"
    );
    let (status, body) = post(
        &h,
        &cookie,
        &format!("/api/runs/{id}/archive"),
        r#"{"anyway":true}"#,
    );
    assert_ne!(
        status, 200,
        "a live agent pane must not be archived: {body}"
    );
}

#[test]
fn a_normal_claude_launch_stays_under_the_terminal_line_limit() {
    // Synthetic: the fixture refuses a submitted line over 1024 bytes, as a
    // canonical-mode terminal does. The default Claude command used to be 1,138+ bytes.
    let dir = tempfile::tempdir().unwrap();
    let h = start_with(dir.path(), "demo", &[("FAKE_HERDR_LINE_LIMIT", "enforce")]);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let run = line_limit_refusal_settles(&h, &cookie, id);
    assert_eq!(run["status"], "running", "{run}");
}

#[test]
fn an_oversized_launch_command_is_refused_before_any_herdr_launch_call() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    // The state directory path appears twice on the Claude command line.
    let mut state = dir.path().to_path_buf();
    while state.as_os_str().len() < 700 {
        state.push("d".repeat(100));
    }
    std::fs::create_dir_all(&state).unwrap();
    let socket = hub_socket(dir.path());
    let h = start_args(
        &state,
        "demo",
        FAKE_HERDR,
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
        &["--socket".into(), socket.to_str().unwrap().into()],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let run = line_limit_refusal_settles(&h, &cookie, id);
    assert_eq!(run["status"], "failed", "{run}");
    assert!(
        run["detail"]
            .as_str()
            .unwrap()
            .contains("nothing was sent to Herdr"),
        "{run}"
    );
    for call in ["tab create", "agent start", "pane run", "agent prompt"] {
        assert_eq!(count(&log, call), 0, "{call}");
    }
}

#[test]
fn a_lost_reply_after_a_line_limit_refusal_reconciles_to_failed() {
    let r = remote(&[
        ("FAKE_HERDR_LINE_LIMIT", "1"),
        ("FAKE_HERDR_START_DELAY", "3"),
    ]);
    wait_host(&r.hub, &r.cookie, "remote connected", |v| {
        v["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (st, v) = remote_launch(&r.hub, &r.cookie, &ws, r._dir.path().to_str().unwrap());
    assert_eq!(st, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("start attempted on spoke", || {
        count(&r.spoke_log, "agent start") == 1
    });
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_until("lost start unknown", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "unknown"
    });
    let journal_path = r._dir.path().join("spoke/journal.json");
    wait_until("durable line-limit refusal", || {
        std::fs::read(&journal_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .is_some_and(|j| j[format!("{id}:start")]["reply"]["ok"] == false)
    });
    std::fs::remove_file(&r.down).unwrap();
    wait_until("refusal reconciles to failed", || {
        let v = run_view(&r.hub, &r.cookie, &id);
        v["status"] == "failed"
            && v["detail"]
                .as_str()
                .is_some_and(|d| d.contains("canonical mode"))
    });
    assert_eq!(count(&r.spoke_log, "agent start"), 1);
}

#[test]
fn an_ordinary_start_failure_stays_launch_outcome_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let h = start_with(dir.path(), "demo", &[("FAKE_HERDR_NOT_READY", "1")]);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let run = line_limit_refusal_settles(&h, &cookie, id);
    assert_eq!(run["status"], "unknown", "{run}");
    assert!(run["detail"]
        .as_str()
        .unwrap()
        .contains("Launch outcome unknown"));
    let continuations = get(&h, &cookie, &format!("/api/runs/{id}/continuations"));
    assert_eq!(
        continuations["continuation"]["launch_again"]["enabled"], false,
        "{continuations}"
    );
}

#[test]
fn trust_actions_accept_the_wrapped_physical_checkout_path() {
    let dir = tempfile::tempdir().unwrap();
    let checkout = dir.path().join("physical-checkout");
    std::fs::create_dir(&checkout).unwrap();
    let link = dir.path().join("alias");
    std::os::unix::fs::symlink(&checkout, &link).unwrap();
    let canonical = checkout.canonicalize().unwrap();
    let path = canonical.to_str().unwrap();
    let (part, rest) = path.split_at(path.len() - 8);
    let trust = dir.path().join("trust");
    std::fs::write(
        &trust,
        format!("Accessing workspace:\n\n {part}\n {rest}\n\n"),
    )
    .unwrap();
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude"}]}"#).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_TRUST", trust.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (status, response) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":link}).to_string(),
    );
    assert_eq!(status, 200, "{response}");
    let id = response["run"]["id"].as_str().unwrap();
    let mut run = serde_json::Value::Null;
    wait_until("trust dialog on the aliased checkout", || {
        run = run_view(&h, &cookie, id);
        run["awaiting_owner"] == "trust_folder"
    });
    assert!(run["trust_request_id"].is_string(), "{run}");
}

#[test]
fn trust_dialog_holds_the_launch_for_the_owner_instead_of_failing_it() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    let trust = dir.path().join("trust-dialog");
    let panes = dir.path().join("panes.json");
    std::fs::write(&trust, "").unwrap();
    write_pane_snapshot(
        &panes,
        r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9","agent":"claude"}]}}"#,
    )
    .unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_TRUST", trust.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let cwd = dir.path().to_str().unwrap();
    let (st, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({ "cwd": cwd }).to_string(),
    );
    assert_eq!(st, 200);
    let id = v["run"]["id"].as_str().unwrap().to_string();

    // The run is waiting for the owner, not failed, and its pane can be opened.
    let deadline = Instant::now() + Duration::from_secs(10);
    let run = loop {
        let r = run_view(&h, &cookie, &id);
        if !r["awaiting_owner"].is_null() {
            break r;
        }
        assert!(Instant::now() < deadline, "never waited: {r}");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(run["status"], "launching");
    assert_eq!(run["awaiting_owner"], "trust_folder");
    assert!(
        run["detail"]
            .as_str()
            .unwrap()
            .starts_with("Waiting for owner: Claude Code asks whether to trust"),
        "{run}"
    );
    assert_eq!(run["verification"]["state"], "verified");
    assert_eq!(run["verification"]["controls"][0], "focus");
    let (st, _) = post(&h, &cookie, &format!("/api/runs/{id}/focus"), "");
    assert_eq!(st, 200);

    // The owner answers in the pane; Drover notices and finishes the launch.
    std::fs::remove_file(&trust).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let run = loop {
        let r = run_view(&h, &cookie, &id);
        if r["status"] != "launching" {
            break r;
        }
        assert!(Instant::now() < deadline, "never finished: {r}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(run["status"], "running", "{run}");
    assert!(run["awaiting_owner"].is_null());
    assert_eq!(run["detail"], "Claude Code is ready");
}

#[test]
fn a_launch_waits_for_claude_to_start_after_the_trust_dialog_closes() {
    let dir = tempfile::tempdir().unwrap();
    let trust = dir.path().join("trust-dialog");
    let panes = dir.path().join("panes.json");
    let with_agent = r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9","agent":"claude"}]}}"#;
    let without_agent = r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9"}]}}"#;
    std::fs::write(&trust, "").unwrap();
    write_pane_snapshot(&panes, with_agent).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_TRUST", trust.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({ "cwd": dir.path().to_str().unwrap() }).to_string(),
    );
    let id = v["run"]["id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(10);
    while run_view(&h, &cookie, &id)["awaiting_owner"].is_null() {
        assert!(Instant::now() < deadline, "never waited");
        std::thread::sleep(Duration::from_millis(50));
    }

    // The dialog closes but Herdr does not report Claude Code yet: keep waiting.
    write_pane_snapshot(&panes, without_agent).unwrap();
    std::fs::remove_file(&trust).unwrap();
    std::thread::sleep(Duration::from_millis(3500));
    let run = run_view(&h, &cookie, &id);
    assert_eq!(run["status"], "launching", "{run}");

    // Once Herdr reports Claude Code, the run is running.
    write_pane_snapshot(&panes, with_agent).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let run = loop {
        let r = run_view(&h, &cookie, &id);
        if r["status"] != "launching" {
            break r;
        }
        assert!(Instant::now() < deadline, "never finished: {r}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(run["status"], "running", "{run}");
}

#[test]
fn a_cancelled_ask_leaves_the_saved_answer_undelivered_and_retrievable() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run_id = v["run"]["id"].as_str().unwrap();
    let cfg = dir
        .path()
        .canonicalize()
        .unwrap()
        .join(format!("state/mcp/{run_id}.json"));
    let mut mcp = McpClient::from_config(cfg.to_str().unwrap());

    // Ask with a long wait, then cancel the call as the CLI does on Esc.
    let call = mcp.tool_send(
        "drover_ask_question",
        serde_json::json!({"question":"Proceed?","wait_seconds":3600}),
    );
    let q = wait_for_question(&h, &cookie);
    let qid = q["id"].as_str().unwrap().to_string();
    writeln!(
        mcp.child.stdin.as_mut().unwrap(),
        r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{call}}}}}"#
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(300));

    // The answer is saved but never delivered to a call nobody is waiting on.
    let host = format!("127.0.0.1:{}", h.port);
    let (st, _, _) = req(
        h.port,
        "POST",
        &format!("/api/questions/{qid}/answer"),
        &host,
        Some(&cookie),
        Some(r#"{"answer":"go"}"#),
    );
    assert_eq!(st, 200);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(questions(&h, &cookie)[0]["status"], "answer_saved");

    // The agent can still retrieve it by ID on the same bridge.
    let (err, text) = mcp.tool("drover_get_answer", serde_json::json!({"question_id": qid}));
    assert!(!err && text.contains("go"), "{text}");
}

#[test]
fn overview_lists_projects_by_priority_then_stored_position() {
    let dir = tempfile::tempdir().unwrap();
    // Older state has no rank data and keeps its file order within a bucket.
    std::fs::write(
        state_file(dir.path()),
        r#"{"projects":[{"id":"p_a","name":"A"},{"id":"p_b","name":"B"},{"id":"p_c","name":"C"}],"workstreams":[]}"#,
    )
    .unwrap();
    let mut h = start(dir.path(), "demo");
    let cookie = login(&h);
    let host = format!("127.0.0.1:{}", h.port);
    let names = |h: &Hub| -> Vec<String> {
        let o = json(&req(h.port, "GET", "/api/overview", &host, Some(&cookie), None).2);
        o["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(names(&h), ["A", "B", "C"]);
    let (status, _) = post(
        &h,
        &cookie,
        "/api/projects/p_a/priority",
        r#"{"priority":"later"}"#,
    );
    assert_eq!(status, 200);
    let (status, _) = post(
        &h,
        &cookie,
        "/api/projects/p_c/priority",
        r#"{"priority":"now"}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(names(&h), ["C", "B", "A"]);
    h.child.kill().unwrap();
    h.child.wait().unwrap();
}

#[test]
fn move_endpoints_reorder_within_a_bucket_validate_and_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        state_file(dir.path()),
        r#"{"projects":[{"id":"p_a","name":"A"},{"id":"p_b","name":"B"}],"workstreams":[{"id":"w_1","project_id":"p_a","name":"w1"},{"id":"w_2","project_id":"p_a","name":"w2"}]}"#,
    )
    .unwrap();
    let mut h = start(dir.path(), "demo");
    let cookie = login(&h);
    let host = format!("127.0.0.1:{}", h.port);
    let order = |h: &Hub, cookie: &str, list: &str| -> Vec<String> {
        let o = json(&req(h.port, "GET", "/api/overview", &host, Some(cookie), None).2);
        o[list]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_str().unwrap().to_string())
            .collect()
    };
    let (status, _, body) = req(
        h.port,
        "POST",
        "/api/projects/p_b/move",
        &host,
        Some(&cookie),
        Some(r#"{"direction":"up"}"#),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(json(&body)["project"]["id"], "p_b");
    let (status, value) = post(
        &h,
        &cookie,
        "/api/workstreams/w_2/move",
        r#"{"direction":"up"}"#,
    );
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["workstream"]["id"], "w_2");
    assert_eq!(order(&h, &cookie, "projects"), ["p_b", "p_a"]);
    assert_eq!(order(&h, &cookie, "workstreams"), ["w_2", "w_1"]);
    // The edge is a successful no-op.
    let (status, _) = post(
        &h,
        &cookie,
        "/api/projects/p_b/move",
        r#"{"direction":"up"}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(order(&h, &cookie, "projects"), ["p_b", "p_a"]);
    // Owner authentication, unknown ids and bad directions.
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/projects/p_a/move",
            &host,
            None,
            Some(r#"{"direction":"up"}"#)
        )
        .0,
        401
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/projects/missing/move",
            r#"{"direction":"up"}"#
        )
        .0,
        400
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/workstreams/missing/move",
            r#"{"direction":"down"}"#
        )
        .0,
        400
    );
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/projects/p_a/move",
            &host,
            Some(&cookie),
            Some(r#"{"direction":"left"}"#)
        )
        .0,
        422
    );
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    assert_eq!(order(&h, &cookie, "projects"), ["p_b", "p_a"]);
    assert_eq!(order(&h, &cookie, "workstreams"), ["w_2", "w_1"]);
}

#[test]
fn priorities_default_validate_and_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    // State written before priority existed must still load.
    std::fs::write(state_file(dir.path()), r#"{"projects":[{"id":"p_old","name":"Old"}],"workstreams":[{"id":"w_old","project_id":"p_old","name":"Old work"}]}"#).unwrap();
    let mut h = start(dir.path(), "demo");
    let cookie = login(&h);
    let host = format!("127.0.0.1:{}", h.port);
    let overview = json(&req(h.port, "GET", "/api/overview", &host, Some(&cookie), None).2);
    assert_eq!(overview["projects"][0]["priority"], "next");
    assert_eq!(overview["workstreams"][0]["priority"], "next");
    let (_, project) = post(&h, &cookie, "/api/projects", r#"{"name":"New"}"#);
    assert_eq!(project["project"]["priority"], "next");
    let (_, workstream) = post(
        &h,
        &cookie,
        "/api/projects/p_old/workstreams",
        r#"{"name":"New work"}"#,
    );
    assert_eq!(workstream["workstream"]["priority"], "next");
    for priority in ["now", "later", "next", "parked"] {
        let body = format!(r#"{{"priority":"{priority}"}}"#);
        for (path, field) in [
            ("/api/projects/p_old/priority", "project"),
            ("/api/workstreams/w_old/priority", "workstream"),
        ] {
            let (status, value) = post(&h, &cookie, path, &body);
            assert_eq!(status, 200, "{value}");
            assert_eq!(value[field]["priority"], priority);
        }
    }
    // Setters require owner authentication; unknown IDs and values do not mutate state.
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/projects/p_old/priority",
            &host,
            None,
            Some(r#"{"priority":"now"}"#)
        )
        .0,
        401
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/projects/missing/priority",
            r#"{"priority":"now"}"#
        )
        .0,
        400
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/workstreams/missing/priority",
            r#"{"priority":"now"}"#
        )
        .0,
        400
    );
    // Invalid enum payload has a plain text framework response.
    assert_eq!(
        req(
            h.port,
            "POST",
            "/api/projects/p_old/priority",
            &host,
            Some(&cookie),
            Some(r#"{"priority":"urgent"}"#)
        )
        .0,
        422
    );
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let host = format!("127.0.0.1:{}", h.port);
    let overview = json(&req(h.port, "GET", "/api/overview", &host, Some(&cookie), None).2);
    // Lists are ranked: the new next-priority items now precede the parked ones.
    let find = |list: &str, id: &str| {
        overview[list]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(find("projects", "p_old")["priority"], "parked");
    assert_eq!(find("workstreams", "w_old")["priority"], "parked");
    assert_eq!(overview["projects"][1]["id"], "p_old");
}

#[test]
fn status_artifact_syntax_is_preflighted_before_any_report_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let c = login(&h);
    let w = workstream(&h, &c);
    let (status, reply) = post(
        &h,
        &c,
        &format!("/api/workstreams/{w}/runs"),
        &serde_json::json!({"cwd":dir.path()}).to_string(),
    );
    assert_eq!(status, 200);
    let run = reply["run"]["id"].as_str().unwrap();
    wait_until("reporting run", || {
        run_view(&h, &c, run)["status"] == "running"
    });
    let configs = dir.path().join("mcp-test");
    drover::mcp::launch_args(
        &configs,
        std::path::Path::new(env!("CARGO_BIN_EXE_drover")),
        &hub_socket(dir.path()),
        run,
    )
    .unwrap();
    let mut mcp = McpClient::from_config(configs.join(format!("{run}.json")).to_str().unwrap());
    let good = |id: &str| serde_json::json!({"report_id":id,"reference":{"kind":"url","url":format!("https://example.test/{id}")}});
    let (error,_)=mcp.tool("drover_report_status",serde_json::json!({"message":"PR ready","artifacts":[good("one"),{"report_id":"bad","reference":{"kind":"url","url":"ftp://bad.example/x"}},good("two")]}));
    assert!(error);
    assert!(
        run_view(&h, &c, run)["reported_status"].is_null(),
        "invalid artifact syntax partially saved the status"
    );
    assert!(get(&h, &c, "/api/artifacts")["artifact_data"]["artifacts"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(
        mcp.tool(
            "drover_report_status",
            serde_json::json!({"message":"Bad array","artifacts":{}})
        )
        .0
    );
    assert!(run_view(&h, &c, run)["reported_status"].is_null());
    assert!(
        !mcp.tool(
            "drover_report_status",
            serde_json::json!({"message":"Ready","artifacts":[good("one"),good("two")]})
        )
        .0
    );
    assert_eq!(
        get(&h, &c, "/api/artifacts")["artifact_data"]["artifacts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let mut conflict = good("one");
    conflict["reference"]["url"] = serde_json::json!("https://example.test/conflict");
    let (error,summary)=mcp.tool("drover_report_status",serde_json::json!({"message":"Runtime partial","artifacts":[good("three"),conflict,good("four")]}));
    assert!(error);
    assert_eq!(
        get(&h, &c, "/api/artifacts")["artifact_data"]["artifacts"]
            .as_array()
            .unwrap()
            .len(),
        4,
        "runtime refusal silently dropped later artifacts"
    );
    assert!(
        summary.contains("Status already reported; do not resend it")
            && summary.contains("Only the refused artifacts need resending")
            && summary.contains("three")
            && summary.contains("four")
            && summary.contains("one"),
        "partial result did not explain what applied: {summary}"
    );
}

#[test]
fn all_cli_adapters_launch_report_and_answer_with_scoped_mcp() {
    for cli in ["claude", "codex", "opencode"] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let h = start_with(
            dir.path(),
            "demo",
            &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
        );
        let cookie = login(&h);
        let ws = workstream(&h, &cookie);
        let (status, response) = post(
            &h,
            &cookie,
            &format!("/api/workstreams/{ws}/runs"),
            &serde_json::json!({"cwd":dir.path(),"cli":cli}).to_string(),
        );
        assert_eq!(status, 200, "{response}");
        let id = response["run"]["id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let r = run_view(&h, &cookie, id);
            if r["status"] == "running" {
                assert_eq!(r["cli"], cli);
                break;
            }
            assert!(Instant::now() < deadline, "{r}");
            std::thread::sleep(Duration::from_millis(50));
        }
        let calls = std::fs::read_to_string(&log).unwrap();
        let start = calls
            .lines()
            .find(|line| line.contains(&format!("agent start {id} ")))
            .unwrap();
        let mut mcp = if cli == "claude" {
            let config = start
                .split("--mcp-config ")
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            McpClient::from_config(config)
        } else {
            let (command, args) = if cli == "codex" {
                let command: String = serde_json::from_str(
                    start
                        .split("mcp_servers.drover.command=")
                        .nth(1)
                        .unwrap()
                        .split(" -c ")
                        .next()
                        .unwrap(),
                )
                .unwrap();
                let args: Vec<String> = serde_json::from_str(
                    start
                        .split("mcp_servers.drover.args=")
                        .nth(1)
                        .unwrap()
                        .split(" -c ")
                        .next()
                        .unwrap(),
                )
                .unwrap();
                (command, args)
            } else {
                let config: serde_json::Value = serde_json::from_str(
                    calls
                        .lines()
                        .find(|line| line.contains("tab create") && line.contains(id))
                        .unwrap()
                        .split("OPENCODE_CONFIG_CONTENT=")
                        .nth(1)
                        .unwrap(),
                )
                .unwrap();
                let command = config["mcp"]["servers"]["drover"]["command"]
                    .as_array()
                    .unwrap();
                (
                    command[0].as_str().unwrap().to_owned(),
                    command[1..]
                        .iter()
                        .map(|a| a.as_str().unwrap().to_owned())
                        .collect(),
                )
            };
            let expected: Vec<String> = vec![
                "mcp".into(),
                "--socket".into(),
                hub_socket(dir.path())
                    .canonicalize()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .into(),
                "--run".into(),
                id.into(),
            ];
            assert_eq!(
                args, expected,
                "actual launched MCP command has the wrong scope for {cli}"
            );
            McpClient::from_command(&command, &args)
        };
        assert!(
            !mcp.tool(
                "drover_report_status",
                serde_json::json!({"message":"Adapter ready"})
            )
            .0
        );
        mcp.tool_send(
            "drover_ask_question",
            serde_json::json!({"question":"Adapter choice?","choices":["yes","no"]}),
        );
        let q = wait_for_question(&h, &cookie);
        let qid = q["id"].as_str().unwrap();
        assert_eq!(
            post(
                &h,
                &cookie,
                &format!("/api/questions/{qid}/answer"),
                r#"{"answer":"yes"}"#
            )
            .0,
            200
        );
        let answer = mcp.recv();
        assert!(answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("yes"));
        let calls = std::fs::read_to_string(log).unwrap();
        assert!(calls.contains(&format!("--kind {cli}")), "{calls}");
        if cli == "codex" {
            assert!(calls.contains("mcp_servers.drover.command="));
            assert!(calls.contains("tool_timeout_sec=3700"));
        }
        if cli == "opencode" {
            assert!(calls.contains("--env OPENCODE_CONFIG_CONTENT="));
            assert!(calls.contains("--standalone"));
        }
    }
}

#[test]
fn native_trust_checks_identity_exact_request_and_deduplicates_input() {
    for allow in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let trust = dir.path().join("trust");
        let panes = dir.path().join("panes");
        let log = dir.path().join("log");
        std::fs::write(&trust, format!("Directory: {}\n", dir.path().display())).unwrap();
        let snapshot = serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_status":"blocked"}]});
        write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
        let h = start_with(
            dir.path(),
            "demo",
            &[
                ("FAKE_HERDR_TRUST", trust.to_str().unwrap()),
                ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
                ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ],
        );
        let cookie = login(&h);
        let ws = workstream(&h, &cookie);
        let (_, v) = post(
            &h,
            &cookie,
            &format!("/api/workstreams/{ws}/runs"),
            &serde_json::json!({"cwd":dir.path()}).to_string(),
        );
        let id = v["run"]["id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let request = loop {
            let r = run_view(&h, &cookie, id);
            if let Some(req) = r["trust_request_id"].as_str() {
                break req.to_string();
            }
            assert!(Instant::now() < deadline, "{r}");
            std::thread::sleep(Duration::from_millis(50));
        };
        let path = format!("/api/runs/{id}/trust");
        let body = serde_json::json!({"request_id":request,"allow":allow}).to_string();
        assert_eq!(
            post(
                &h,
                &cookie,
                &path,
                &serde_json::json!({"request_id":"stale","allow":allow}).to_string()
            )
            .0,
            400
        );
        let mut reused = snapshot.clone();
        reused["panes"][0]["terminal_id"] = serde_json::json!("other");
        write_pane_snapshot(&panes, reused.to_string()).unwrap();
        assert_eq!(post(&h, &cookie, &path, &body).0, 400);
        write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
        assert_eq!(post(&h, &cookie, &path, &body).0, 200);
        assert_eq!(post(&h, &cookie, &path, &body).0, 200);
        // The fixture remains Claude-ready even for Exit: model the race in
        // which an in-pane Trust choice won. Exit must report a conflict.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let r = run_view(&h, &cookie, id);
            if r["status"] == "running" {
                assert_eq!(
                    r["trust_decision"]["outcome"],
                    if allow { "confirmed" } else { "conflicted" }
                );
                break;
            }
            assert!(Instant::now() < deadline, "{r}");
            std::thread::sleep(Duration::from_millis(50));
        }

        let calls = std::fs::read_to_string(log).unwrap();
        assert_eq!(
            calls
                .lines()
                .filter(|l| l.contains("agent send-keys"))
                .count(),
            1,
            "{calls}"
        );
        assert!(
            calls.contains(if allow {
                "agent send-keys w1:p9 down enter"
            } else {
                "agent send-keys w1:p9 enter"
            }),
            "{calls}"
        );
    }
}

#[test]
fn saved_answer_wakes_only_verified_idle_session_once_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes");
    let log = dir.path().join("log");
    let snapshot = serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"codex","agent_session":null,"agent_status":"working"}]});
    write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
    let envs = [
        ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ("FAKE_HERDR_PROMPT_FAIL", "1"),
    ];
    let mut h = start_with(dir.path(), "demo", &envs);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":dir.path(),"cli":"codex"}).to_string(),
    );
    let id = v["run"]["id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while run_view(&h, &cookie, id)["status"] != "running" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    let cfgdir = dir.path().join("test-mcp");
    drover::mcp::launch_args(
        &cfgdir,
        std::path::Path::new(env!("CARGO_BIN_EXE_drover")),
        &hub_socket(dir.path()),
        id,
    )
    .unwrap();
    let mut mcp = McpClient::from_config(cfgdir.join(format!("{id}.json")).to_str().unwrap());
    let mut reported = snapshot.clone();
    reported["panes"][0]["agent_session"] = serde_json::json!("session-21");
    write_pane_snapshot(&panes, reported.to_string()).unwrap();
    assert!(
        !mcp.tool(
            "drover_report_status",
            serde_json::json!({"message":"First turn"})
        )
        .0
    );
    assert_eq!(run_view(&h, &cookie, id)["agent_session"], "session-21");
    assert!(mcp
        .tool(
            "drover_ask_question",
            serde_json::json!({"question":"Wake?","wait_seconds":0})
        )
        .1
        .contains("No answer yet"));
    let q = wait_for_question(&h, &cookie);
    let qid = q["id"].as_str().unwrap();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/questions/{qid}/answer"),
            r#"{"answer":"saved"}"#
        )
        .0,
        200
    );
    let mut reused = snapshot.clone();
    reused["panes"][0]["agent_status"] = serde_json::json!("idle");
    reused["panes"][0]["agent_session"] = serde_json::json!("replacement");
    write_pane_snapshot(&panes, reused.to_string()).unwrap();
    assert_call_counts_stay(&log, &[("agent prompt", 0)]);
    assert!(!std::fs::read_to_string(&log)
        .unwrap()
        .contains("agent prompt"));
    reused["panes"][0]["agent_session"] = serde_json::json!("session-21");
    write_pane_snapshot(&panes, reused.to_string()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while questions(&h, &cookie)[0]["wake_outcome"] != "delivery_unknown" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(questions(&h, &cookie)[0]["status"], "answer_saved");
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    let h = start_with(dir.path(), "demo", &envs);
    assert_call_counts_stay(&log, &[("agent prompt", 1)]);
    assert_eq!(
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|l| l.contains("agent prompt"))
            .count(),
        1
    );
    assert!(mcp
        .tool("drover_get_answer", serde_json::json!({"question_id":qid}))
        .1
        .contains("saved"));
    drop(h);
}

#[test]
fn unsupported_startup_native_request_offers_only_the_verified_pane() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes");
    write_pane_snapshot(&panes,serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"codex","agent_status":"blocked"}]}).to_string()).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
            ("FAKE_HERDR_NOT_READY", "1"),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":dir.path(),"cli":"codex"}).to_string(),
    );
    let id = v["run"]["id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let r = run_view(&h, &cookie, id);
        if r["status"] == "running" {
            assert_eq!(r["native_blocked"], true);
            assert_eq!(r["verification"]["controls"], serde_json::json!(["focus"]));
            assert!(r["trust_request_id"].is_null());
            break;
        }
        assert!(Instant::now() < deadline, "{r}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn startup_mcp_pins_session_before_readiness_and_missing_observation_does_not_clear_it() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes");
    let log = dir.path().join("calls");
    let mut snapshot = serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"codex","agent_session":"first-session","agent_status":"working"}]});
    write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
            ("FAKE_HERDR_START_DELAY", "3"),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":dir.path(),"cli":"codex"}).to_string(),
    );
    let id = v["run"]["id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let r = run_view(&h, &cookie, id);
        if !r["pane_id"].is_null() {
            assert_eq!(r["status"], "launching");
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let cfgdir = dir.path().join("bridge");
    drover::mcp::launch_args(
        &cfgdir,
        std::path::Path::new(env!("CARGO_BIN_EXE_drover")),
        &hub_socket(dir.path()),
        id,
    )
    .unwrap();
    let mut mcp = McpClient::from_config(cfgdir.join(format!("{id}.json")).to_str().unwrap());
    assert!(
        !mcp.tool(
            "drover_report_status",
            serde_json::json!({"message":"Startup report"})
        )
        .0
    );
    assert_eq!(run_view(&h, &cookie, id)["agent_session"], "first-session");
    assert!(mcp
        .tool(
            "drover_ask_question",
            serde_json::json!({"question":"Startup question?","wait_seconds":0})
        )
        .1
        .contains("No answer yet"));
    let q = wait_for_question(&h, &cookie);
    let qid = q["id"].as_str().unwrap();
    snapshot["panes"][0]["agent_session"] = serde_json::Value::Null;
    write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/questions/{qid}/answer"),
            r#"{"answer":"yes"}"#
        )
        .0,
        200
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let r = run_view(&h, &cookie, id);
        if r["status"] == "running" {
            assert_eq!(r["agent_session"], "first-session");
            break;
        }
        assert!(Instant::now() < deadline, "{r}");
        std::thread::sleep(Duration::from_millis(50));
    }
    snapshot["panes"][0]["agent_session"] = serde_json::json!("first-session");
    snapshot["panes"][0]["agent_status"] = serde_json::json!("idle");
    write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while questions(&h, &cookie)[0]["wake_outcome"] != "submitted" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        std::fs::read_to_string(log)
            .unwrap()
            .lines()
            .filter(|l| l.contains("agent prompt"))
            .count(),
        1
    );
}

#[test]
fn restarting_on_another_named_herdr_server_refuses_wake_and_controls_for_old_runs() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes");
    let log = dir.path().join("calls");
    let mut snapshot = serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"codex","agent_session":"same-session-id","agent_status":"working"}]});
    write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
    let envs = [
        ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ("FAKE_HERDR_ALLOW_SESSION", "other-server"),
    ];
    let mut h = start_with(dir.path(), "demo", &envs);
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd":dir.path(),"cli":"codex"}).to_string(),
    );
    let id = v["run"]["id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while run_view(&h, &cookie, id)["status"] != "running" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    let cfgdir = dir.path().join("bridge");
    drover::mcp::launch_args(
        &cfgdir,
        std::path::Path::new(env!("CARGO_BIN_EXE_drover")),
        &hub_socket(dir.path()),
        id,
    )
    .unwrap();
    let mut mcp = McpClient::from_config(cfgdir.join(format!("{id}.json")).to_str().unwrap());
    mcp.tool(
        "drover_ask_question",
        serde_json::json!({"question":"Old server question?","wait_seconds":0}),
    );
    let q = wait_for_question(&h, &cookie);
    let qid = q["id"].as_str().unwrap();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/questions/{qid}/answer"),
            r#"{"answer":"yes"}"#
        )
        .0,
        200
    );
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    snapshot["panes"][0]["agent_status"] = serde_json::json!("idle");
    write_pane_snapshot(&panes, snapshot.to_string()).unwrap();
    let h = start_with(dir.path(), "other-server", &envs);
    let cookie = login(&h);
    assert_eq!(
        run_view(&h, &cookie, id)["verification"]["state"],
        "unverified"
    );
    assert_eq!(
        post(&h, &cookie, &format!("/api/runs/{id}/focus"), "").0,
        400
    );
    assert_call_counts_stay(&log, &[("agent prompt", 0)]);
    assert!(questions(&h, &cookie)[0]["wake_outcome"].is_null());
    assert!(!std::fs::read_to_string(log)
        .unwrap()
        .contains("agent prompt"));
}

#[test]
fn workflow_preview_rechecks_revision_and_freezes_effective_settings() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"session-workflow","agent_status":"idle"}]}).to_string()).unwrap();
    let mut h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (_, p) = post(&h, &cookie, "/api/projects", r#"{"name":"Workflows"}"#);
    let pid = p["project"]["id"].as_str().unwrap();
    let (_, w) = post(
        &h,
        &cookie,
        &format!("/api/projects/{pid}/workstreams"),
        r#"{"name":"Feature"}"#,
    );
    let ws = w["workstream"]["id"].as_str().unwrap();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/projects/{pid}/execution"),
            &serde_json::json!({"default_host":"local","checkouts":{"local":dir.path()}})
                .to_string()
        )
        .0,
        200
    );
    let fields = serde_json::json!({"name":"Review","instructions":"Read the parser","cli":"claude","model":"sonnet"});
    let (_, f) = post(
        &h,
        &cookie,
        &format!("/api/projects/{pid}/workflows"),
        &fields.to_string(),
    );
    let fid = f["workflow"]["id"].as_str().unwrap();
    let options = serde_json::json!({"workflow_id":fid,"prompt":"Find the edge case"});
    let preview_path = format!("/api/workstreams/{ws}/preview");
    let launch_path = format!("/api/workstreams/{ws}/workflow-runs");
    let (st, p1) = post(&h, &cookie, &preview_path, &options.to_string());
    assert_eq!(st, 200, "{p1}");
    let (_, first) = post(
        &h,
        &cookie,
        &launch_path,
        &serde_json::json!({"request_id":"confirm-first","options":options,"expected":p1["preview"]}).to_string(),
    );
    assert_eq!(first["run"]["launch"]["workflow_revision"], 1);
    let deadline = Instant::now() + Duration::from_secs(10);
    while run_view(&h, &cookie, first["run"]["id"].as_str().unwrap())["launch_prompt_outcome"]
        != "submitted"
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    let edited = serde_json::json!({"workflow_id":fid,"name":"Review","instructions":"Read the tests","cli":"codex","model":"gpt-5.4"});
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/projects/{pid}/workflows"),
            &edited.to_string()
        )
        .0,
        200
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            &launch_path,
            &serde_json::json!({"request_id":"confirm-stale","options":options,"expected":p1["preview"]}).to_string()
        )
        .0,
        400,
        "stale preview launched"
    );
    // The next launched CLI occupies the synthetic new tab.
    write_pane_snapshot(&panes, serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"codex","agent_session":"session-workflow2","agent_status":"idle"}]}).to_string()).unwrap();
    let (_, p2) = post(&h, &cookie, &preview_path, &options.to_string());
    assert_eq!(p2["preview"]["workflow_revision"], 2);
    assert_eq!(p2["preview"]["cli"], "codex");
    let (st, second) = post(
        &h,
        &cookie,
        &launch_path,
        &serde_json::json!({"request_id":"confirm-second","options":options,"expected":p2["preview"]}).to_string(),
    );
    assert_eq!(st, 200, "{second}");
    let (_, repeated) = post(&h,&cookie,&launch_path,&serde_json::json!({"request_id":"confirm-first","options":options,"expected":p1["preview"]}).to_string());
    assert_eq!(repeated["run"]["id"], first["run"]["id"]);
    assert_eq!(post(&h,&cookie,&launch_path,&serde_json::json!({"request_id":"confirm-first","options":options,"expected":p2["preview"]}).to_string()).0,400);
    let (_, other) = post(
        &h,
        &cookie,
        &format!("/api/projects/{pid}/workstreams"),
        r#"{"name":"Other"}"#,
    );
    let other_id = other["workstream"]["id"].as_str().unwrap();
    assert_eq!(post(&h,&cookie,&format!("/api/workstreams/{other_id}/workflow-runs"),&serde_json::json!({"request_id":"tampered-workstream","options":options,"expected":p2["preview"]}).to_string()).0,400);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(&log)
        .unwrap_or_default()
        .contains("Read the tests")
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("--model sonnet"));
    assert!(calls.contains("--model gpt-5.4"));
    assert!(calls.contains("agent prompt w1:p9 Read the tests\n\nFind the edge case"));
    assert_eq!(
        post(
            &h,
            &cookie,
            &preview_path,
            &serde_json::json!({"workflow_id":fid,"prompt":"Task","host":"offline"}).to_string()
        )
        .0,
        400
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            &preview_path,
            &serde_json::json!({"workflow_id":fid,"prompt":"Task","cli":"claude"}).to_string()
        )
        .0,
        400
    );
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    drop(h);
    h = start(dir.path(), "demo");
    let cookie = login(&h);
    let (_,repeated_after_restart)=post(&h,&cookie,&launch_path,&serde_json::json!({"request_id":"confirm-first","options":options,"expected":p1["preview"]}).to_string());
    assert_eq!(repeated_after_restart["run"]["id"], first["run"]["id"]);
    let id = first["run"]["id"].as_str().unwrap();
    let first_after = run_view(&h, &cookie, id);
    assert_eq!(first_after["launch"]["workflow_revision"], 1);
    assert_eq!(
        first_after["launch"]["final_prompt"],
        "Read the parser\n\nFind the edge case"
    );
    assert_eq!(first_after["launch"]["cli"], "claude");
    assert_eq!(
        run_view(&h, &cookie, second["run"]["id"].as_str().unwrap())["launch"]["workflow_revision"],
        2
    );
}

#[test]
fn owner_can_acknowledge_exact_uncertain_inputs_without_resending_or_claiming_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    let w = store.create_workstream(&p.id, "W").unwrap();
    let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    store
        .update_run(&run.id, |r| {
            r.status = drover::state::RunStatus::Unknown;
            r.launch_prompt_outcome = Some(drover::state::InputOutcome::DeliveryUnknown);
            r.trust_decision = Some(drover::state::TrustDecision {
                request_id: "request-a".into(),
                allow: true,
                outcome: drover::state::InputOutcome::DeliveryUnknown,
            });
        })
        .unwrap();
    drop(store);
    let mut h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let path = format!("/api/runs/{}/uncertainty/ack", run.id);
    let request = serde_json::json!({"expected":["initial_task","trust:request-a"]}).to_string();
    let response = req(
        h.port,
        "POST",
        &path,
        &format!("127.0.0.1:{}", h.port),
        Some(&cookie),
        Some(&request),
    );
    assert_eq!(
        response.0, 200,
        "owner cannot acknowledge an inspected uncertain input"
    );
    let acknowledged = run_view(&h, &cookie, &run.id);
    assert_eq!(
        acknowledged["delivery_acknowledgements"],
        serde_json::json!(["initial_task", "trust:request-a"])
    );
    assert_eq!(acknowledged["launch_prompt_outcome"], "delivery_unknown");
    assert_eq!(
        acknowledged["trust_decision"]["outcome"],
        "delivery_unknown"
    );
    assert_eq!(post(&h, &cookie, &path, &request).0, 200);
    let events = get(&h, &cookie, "/api/ledger");
    assert_eq!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"] == "input_uncertainty_acknowledged")
            .count(),
        1
    );
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    drop(h);
    let mut store = open_store(dir.path());
    assert_eq!(
        serde_json::to_value(&store.data.runs[0]).unwrap()["delivery_acknowledgements"],
        serde_json::json!(["initial_task", "trust:request-a"])
    );
    store
        .update_run(&run.id, |r| {
            r.trust_decision.as_mut().unwrap().request_id = "request-b".into()
        })
        .unwrap();
    drop(store);
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    assert_eq!(
        post(&h, &cookie, &path, &request).0,
        400,
        "a stale acknowledgement hid a new uncertain request"
    );
    assert_eq!(
        run_view(&h, &cookie, &run.id)["trust_decision"]["outcome"],
        "delivery_unknown"
    );
    assert_eq!(count(&log, "agent send-keys"), 0);
    assert_eq!(count(&log, "agent prompt"), 0);
}

#[test]
fn uncertain_initial_workflow_prompt_is_not_repeated_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let panes = dir.path().join("panes");
    write_pane_snapshot(&panes,serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"first-conversation","agent_status":"idle"}]}).to_string()).unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    let ws = store.create_workstream(&p.id, "W").unwrap();
    store
        .configure_project(
            &p.id,
            Some("local".into()),
            [("local".into(), dir.path().to_str().unwrap().into())].into(),
        )
        .unwrap();
    let f = store
        .save_workflow(
            &p.id,
            None,
            drover::workflow::WorkflowFields {
                name: "F".into(),
                instructions: "First line\nSecond line".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let options = drover::workflow::LaunchOptions {
        workflow_id: f.id,
        prompt: "Final task".into(),
        ..Default::default()
    };
    let expected = drover::workflow::resolve(&store.data, &ws.id, &options).unwrap();
    drop(store);
    let envs = [
        ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ("FAKE_HERDR_PROMPT_FAIL", "1"),
    ];
    let mut h = start_with(dir.path(), "demo", &envs);
    let cookie = login(&h);
    let (st, r) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{}/workflow-runs", ws.id),
        &serde_json::json!({"request_id":"uncertain-initial","options":options,"expected":expected}).to_string(),
    );
    assert_eq!(st, 200, "{r}");
    let id = r["run"]["id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while run_view(&h, &cookie, id)["launch_prompt_outcome"] != "delivery_unknown" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    let count = || {
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|line| line.contains("agent prompt"))
            .count()
    };
    assert_eq!(count(), 1);
    assert!(std::fs::read_to_string(&log)
        .unwrap()
        .contains("First line\nSecond line\n\nFinal task"));
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    drop(h);
    h = start_with(dir.path(), "demo", &envs);
    let cookie = login(&h);
    assert_eq!(
        run_view(&h, &cookie, id)["launch_prompt_outcome"],
        "delivery_unknown"
    );
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(count(), 1);
    assert_eq!(
        run_view(&h, &cookie, id)["agent_session"],
        "first-conversation"
    );
}

fn background_state(dir: &std::path::Path) -> serde_json::Value {
    std::fs::read(state_file(dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(serde_json::json!({}))
}

#[test]
fn background_local_observation_ages_native_requests_before_any_owner_poll() {
    let dir = tempfile::tempdir().unwrap();
    let panes_path = dir.path().join("panes.json");
    let mut panes = serde_json::json!({"panes":[{"pane_id":"p1","terminal_id":"t1","agent":"claude","agent_session":"s1","agent_status":"working"},{"pane_id":"p2","terminal_id":"t2","agent":"claude","agent_session":"s2","agent_status":"working"}]});
    write_pane_snapshot(&panes_path, panes.to_string()).unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    let w = store.create_workstream(&p.id, "W").unwrap();
    let mut ids = Vec::new();
    for n in [2, 1] {
        let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = drover::state::RunStatus::Running;
                r.pane_id = Some(format!("p{n}"));
                r.terminal_id = Some(format!("t{n}"));
                r.agent_session = Some(format!("s{n}"));
            })
            .unwrap();
        ids.push(run.id);
    }
    drop(store);
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_PANES", panes_path.to_str().unwrap())],
    );
    let attention = |id: &str| {
        background_state(dir.path())["runs"]
            .as_array()
            .and_then(|rs| rs.iter().find(|r| r["id"] == id))
            .and_then(|r| r["attention_since_ms"].as_u64())
    };
    panes["panes"][0]["agent_status"] = serde_json::json!("blocked");
    write_pane_snapshot(&panes_path, panes.to_string()).unwrap();
    wait_until("background age of first native prompt", || {
        attention(&ids[1]).is_some()
    });
    let first = attention(&ids[1]).unwrap();
    assert!(attention(&ids[0]).is_none());
    panes["panes"][1]["agent_status"] = serde_json::json!("blocked");
    write_pane_snapshot(&panes_path, panes.to_string()).unwrap();
    wait_until("background age of second native prompt", || {
        attention(&ids[0]).is_some()
    });
    assert!(first < attention(&ids[0]).unwrap());
    let cookie = login(&h);
    let views = get(&h, &cookie, "/api/run-summaries/v1");
    let first_view = views["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == ids[1])
        .unwrap();
    assert_eq!(first_view["attention_since_ms"], first);
}

#[test]
fn background_local_observation_separates_outages_that_recover_without_owner_polls() {
    let dir = tempfile::tempdir().unwrap();
    let outage = dir.path().join("offline");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_OUTAGE", outage.to_str().unwrap())],
    );
    let cookie = login(&h);
    std::fs::write(&outage, "").unwrap();
    wait_until("background local outage", || {
        background_state(dir.path())["host_outages"]["demo"]["id"].is_string()
    });
    let first = background_state(dir.path())["host_outages"]["demo"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/host-warning/dismiss",
            &serde_json::json!({"outage_id":first}).to_string()
        )
        .0,
        200
    );
    std::fs::remove_file(&outage).unwrap();
    wait_until("background reconnect", || {
        background_state(dir.path())["host_outages"]["demo"].is_null()
    });
    std::fs::write(&outage, "").unwrap();
    wait_until("new background outage", || {
        background_state(dir.path())["host_outages"]["demo"]["id"]
            .as_str()
            .is_some_and(|id| id != first)
    });
    assert_eq!(
        background_state(dir.path())["host_outages"]["demo"]["dismissed"],
        false
    );
}

#[test]
fn host_outage_dismissal_is_shared_durable_and_counts_only_affected_runs() {
    let dir = tempfile::tempdir().unwrap();
    let outage_path = dir.path().join("outage");
    std::fs::write(&outage_path, "offline").unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    let ws = store.create_workstream(&p.id, "W").unwrap();
    let current = store
        .create_run(&ws.id, "claude", dir.path().to_str().unwrap(), "demo")
        .unwrap();
    store
        .update_run(&current.id, |r| {
            r.status = drover::state::RunStatus::Running
        })
        .unwrap();
    let failed = store
        .create_run(&ws.id, "claude", dir.path().to_str().unwrap(), "demo")
        .unwrap();
    store
        .update_run(&failed.id, |r| r.status = drover::state::RunStatus::Failed)
        .unwrap();
    let foreign = store
        .create_run(
            &ws.id,
            "claude",
            dir.path().to_str().unwrap(),
            "other-session",
        )
        .unwrap();
    store
        .update_run(&foreign.id, |r| {
            r.status = drover::state::RunStatus::Running
        })
        .unwrap();
    drop(store);
    let hold = dir.path().join("hold-old-observation");
    let envs = [
        ("FAKE_HERDR_OUTAGE", outage_path.to_str().unwrap()),
        ("FAKE_HERDR_OUTAGE_HOLD", hold.to_str().unwrap()),
    ];
    let mut h = start_with(dir.path(), "demo", &envs);
    let cookie = login(&h);
    let panes = |h: &Hub, cookie: &str| {
        let (_, _, body) = req(
            h.port,
            "GET",
            "/api/panes",
            &format!("127.0.0.1:{}", h.port),
            Some(cookie),
            None,
        );
        json(&body)
    };
    let first = panes(&h, &cookie);
    let outage_id = first["outage"]["id"].as_str().unwrap();
    assert_eq!(first["affected_run_ids"], serde_json::json!([current.id]));
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/host-warning/dismiss",
            &serde_json::json!({"outage_id":outage_id}).to_string()
        )
        .0,
        200
    );
    assert_eq!(panes(&h, &cookie)["outage"]["dismissed"], true);
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    drop(h);
    h = start_with(dir.path(), "demo", &envs);
    let cookie = login(&h);
    let after = panes(&h, &cookie);
    assert_eq!(after["outage"]["id"], outage_id);
    assert_eq!(after["outage"]["started_ms"], first["outage"]["started_ms"]);
    assert_eq!(after["outage"]["dismissed"], true);
    assert_eq!(after["affected_run_ids"], first["affected_run_ids"]);
    std::thread::scope(|scope| {
        std::fs::write(&hold, "hold").unwrap();
        let stale = scope.spawn(|| panes(&h, &cookie));
        wait_until("old outage observation held", || {
            hold.with_extension("observed").exists()
        });
        std::fs::remove_file(&outage_path).unwrap();
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            std::fs::remove_file(&hold).unwrap();
        });
        wait_until("healthy observation after outage clears", || {
            panes(&h, &cookie)["outage"].is_null()
        });
        stale.join().unwrap();
    });
    std::fs::write(&outage_path, "offline again").unwrap();
    wait_until("new undismissed outage", || {
        panes(&h, &cookie)["outage"]["dismissed"] == false
    });
    let next = panes(&h, &cookie);
    assert_ne!(next["outage"]["id"], outage_id);
    assert_eq!(next["outage"]["dismissed"], false);
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/host-warning/dismiss",
            &serde_json::json!({"outage_id":outage_id}).to_string()
        )
        .0,
        400
    );
}

// ---- remote hosts: hub, SSH relay and spoke ---------------------------------

const FAKE_SSH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-ssh.sh");

struct Spoke {
    child: ChildGuard,
    socket: std::path::PathBuf,
    _authentication: Option<tempfile::TempDir>,
}

fn start_spoke(dir: &std::path::Path, env: &[(&str, &str)]) -> Spoke {
    start_spoke_session(dir, env, "demo")
}
fn start_spoke_session(dir: &std::path::Path, env: &[(&str, &str)], session: &str) -> Spoke {
    start_spoke_selection(dir, env, Some(session))
}
fn start_spoke_selection(
    dir: &std::path::Path,
    env: &[(&str, &str)],
    session: Option<&str>,
) -> Spoke {
    std::fs::create_dir_all(dir).unwrap();
    let socket = dir.join("spoke.sock");
    let authentication = synthetic_authentication();
    let authentication_path = synthetic_authentication_path(authentication.path(), env);
    let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
    configure_test_child(&mut command, env);
    command
        .envs(env.iter().copied())
        .env("PATH", authentication_path)
        .args(["spoke", "--state-dir"])
        .arg(dir);
    if let Some(session) = session {
        command.args(["--herdr-session", session]);
    }
    command
        .args(["--herdr-bin", FAKE_HERDR])
        .stdout(Stdio::null());
    let mut child = ChildGuard(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("spoke exited before Hello: {status}");
        }
        assert!(Instant::now() < deadline, "spoke did not answer Hello");
        if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&socket) {
            if writeln!(stream, r#"{{"op":"hello"}}"#).is_ok() {
                let mut reader = std::io::BufReader::new(stream);
                if let Ok(line) = read_line_with_timeout(&mut reader, Duration::from_millis(250)) {
                    let response = json(&line);
                    assert_eq!(response["ok"], true, "{response}");
                    assert!(response["data"]["spoke_id"].is_string(), "{response}");
                    return Spoke {
                        _authentication: Some(authentication),
                        child,
                        socket,
                    };
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn explicitly_selected_state_directories_keep_existing_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let hub_state = dir.path().join("hub");
    let spoke_state = dir.path().join("spoke");
    let expected_modes = [&hub_state, &spoke_state].map(|state| {
        std::fs::create_dir(state).unwrap();
        std::fs::set_permissions(state, std::fs::Permissions::from_mode(0o2755)).unwrap();
        // Some macOS filesystems clear setgid during chmod for an unprivileged owner.
        let mode = std::fs::metadata(state).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode & 0o777, 0o755);
        mode
    });
    let _hub = start(&hub_state, "demo");
    let _spoke = start_spoke(&spoke_state, &[]);
    for (state, expected) in [&hub_state, &spoke_state].into_iter().zip(expected_modes) {
        assert_eq!(
            std::fs::metadata(state).unwrap().permissions().mode() & 0o7777,
            expected,
            "{}",
            state.display()
        );
    }
}

#[test]
fn unsupported_state_lock_is_not_reported_as_an_existing_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let injection = if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    };
    for mode in ["hub", "spoke"] {
        let state = dir.path().join(mode);
        let mut child = ChildGuard(
            Command::new(env!("CARGO_BIN_EXE_drover"))
                .args([mode, "--state-dir"])
                .arg(&state)
                .env(injection, &shim)
                .env("TEST_FAIL_FLOCK", "1")
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        wait_until("daemon state lock failure", || {
            child.try_wait().unwrap().is_some()
        });
        assert!(!child.try_wait().unwrap().unwrap().success());
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert!(
            stderr.contains("locking") && stderr.contains(state.to_str().unwrap()),
            "{stderr}"
        );
        assert!(!stderr.contains("already using"), "{stderr}");
        // F2b #23: the failure names the flock requirement and a remedy.
        assert!(
            stderr.contains("flock") && stderr.contains("local --state-dir"),
            "{stderr}"
        );
    }
}

#[test]
fn a_filesystem_without_socket_hard_links_gets_an_actionable_startup_error() {
    // F2b #24: publishing needs link(2); say so instead of a bare EPERM.
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let injection = if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    };
    let state = dir.path().join("hub");
    let output = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["hub", "--state-dir"])
        .arg(&state)
        .env(injection, &shim)
        .env("TEST_FAIL_LINK", "1")
        .stdout(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("publishing")
            && stderr.contains("hard link")
            && stderr.contains("--socket"),
        "{stderr}"
    );
}

#[test]
fn a_second_spoke_names_the_socket_conflict_as_a_spoke() {
    let dir = tempfile::tempdir().unwrap();
    let first = start_spoke(&dir.path().join("first"), &[]);
    let mut second = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["spoke", "--state-dir"])
            .arg(dir.path().join("second"))
            .arg("--socket")
            .arg(&first.socket)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    wait_until("second spoke to refuse", || {
        second.try_wait().unwrap().is_some()
    });
    assert!(!second.try_wait().unwrap().unwrap().success());
    let mut stderr = String::new();
    second
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        stderr.contains("a spoke is already listening on"),
        "{stderr}"
    );
}

#[test]
fn spoke_readiness_waits_for_identity_commit_and_hello() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let state = dir.path().join("spoke");
    let identity = state.join("spoke-id");
    let injection = if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    };
    std::thread::scope(|scope| {
        let (ready, result) = std::sync::mpsc::channel();
        let identity = &identity;
        scope.spawn(move || {
            let spoke = start_spoke(
                &state,
                &[
                    (injection, shim.to_str().unwrap()),
                    ("TEST_HOLD_RENAME", identity.to_str().unwrap()),
                ],
            );
            ready.send(spoke).ok();
        });
        wait_until("spoke identity rename paused", || {
            identity.with_extension("entered").exists()
        });
        let early = result.recv_timeout(Duration::from_millis(250));
        std::fs::write(identity.with_extension("release"), "").unwrap();
        assert!(
            matches!(early, Err(std::sync::mpsc::RecvTimeoutError::Timeout)),
            "spoke was reported ready before its identity was committed"
        );
        let spoke = result.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            spoke_rpc(&spoke, serde_json::json!({"op":"hello"}))["data"]["spoke_id"].is_string()
        );
    });
}

/// A hub with one remote host `linux`, reached through the fake ssh.
fn start_remote_hub(dir: &std::path::Path, spoke: &Spoke, env: &[(&str, &str)]) -> Hub {
    std::fs::create_dir_all(dir).unwrap();
    let extra: Vec<String> = [
        "--host",
        "linux=fakehost",
        "--ssh-bin",
        FAKE_SSH,
        "--remote-drover",
        env!("CARGO_BIN_EXE_drover"),
        "--spoke-socket",
        spoke.socket.to_str().unwrap(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    start_args(dir, "demo", FAKE_HERDR, env, &extra)
}

fn get(h: &Hub, cookie: &str, path: &str) -> serde_json::Value {
    let host = format!("127.0.0.1:{}", h.port);
    let (_, _, b) = req(h.port, "GET", path, &host, Some(cookie), None);
    json(&b)
}

#[test]
fn workstream_history_is_scoped_private_restartable_and_independent_of_ledger_health() {
    use drover::ledger::LedgerEvent;
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("History project").unwrap();
    let ws = store.create_workstream(&project.id, "History").unwrap();
    let other = store.create_workstream(&project.id, "Other").unwrap();
    drop(store);
    let entry = |id: &str, workstream: &str, kind: &str, at_ms: u64| LedgerEvent {
        auto_close: None,
        run_name: None,
        agent_kind: None,
        id: id.into(),
        at_ms,
        kind: kind.into(),
        actor: "PRIVATE_ACTOR".into(),
        project_id: Some(project.id.clone()),
        project_name: Some("History project".into()),
        workstream_id: Some(workstream.into()),
        workstream_name: None,
        run_id: Some("run_historical".into()),
        artifact_id: Some("artifact_historical".into()),
        reference: Some("PRIVATE_REFERENCE".into()),
        outcome: Some("PRIVATE_QUESTION_AND_ANSWER".into()),
        push: None,
    };
    let ledger = ledger_file(dir.path());
    let entries = [
        entry("asked", &ws.id, "question_asked", 1),
        entry("report1", &ws.id, "status_reported", 2),
        entry("report2", &ws.id, "artifact_reported", 3),
        entry("answered", &ws.id, "question_answered", 4),
        entry("OTHER_WORKSTREAM", &other.id, "question_answered", 999),
    ];
    std::fs::write(
        &ledger,
        entries
            .iter()
            .map(|e| serde_json::to_string(e).unwrap() + "\n")
            .collect::<String>(),
    )
    .unwrap();
    let mut hub = start(dir.path(), "demo");
    let host = format!("127.0.0.1:{}", hub.port);
    let path = format!("/api/workstreams/{}/history", ws.id);
    assert_eq!(req(hub.port, "GET", &path, &host, None, None).0, 401);
    let cookie = login(&hub);
    let value = get(&hub, &cookie, &path);
    assert_eq!(value["history"]["status"], "ready");
    let history = value["history"]["entries"].as_array().unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0]["label"], "Agent question answered");
    assert_eq!(history[1]["report_count"], 2);
    assert_eq!(history[2]["label"], "Agent question asked");
    assert!(!value.to_string().contains("PRIVATE"));
    assert!(!value.to_string().contains("OTHER_WORKSTREAM"));
    assert_eq!(
        get(&hub, &cookie, "/api/workstreams/unknown/history")["ok"],
        false
    );
    hub.child.kill().unwrap();
    hub.child.wait().unwrap();
    let hub = start(dir.path(), "demo");
    let cookie = login(&hub);
    let mut restarted = get(&hub, &cookie, &path);
    let mut expected = value.clone();
    fn strip_cursors(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(fields) => {
                fields.retain(|key, _| !key.ends_with("_cursor"));
                for value in fields.values_mut() {
                    strip_cursors(value);
                }
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    strip_cursors(value);
                }
            }
            _ => {}
        }
    }
    strip_cursors(&mut restarted);
    strip_cursors(&mut expected);
    assert_eq!(restarted, expected);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&ledger)
        .unwrap()
        .write_all(b"{\"unfinished\":")
        .unwrap();
    let partial = get(&hub, &cookie, &path);
    assert_eq!(partial["history"]["status"], "incomplete");
    let mut partial_entries = partial["history"]["entries"].clone();
    let mut expected_entries = value["history"]["entries"].clone();
    strip_cursors(&mut partial_entries);
    strip_cursors(&mut expected_entries);
    assert_eq!(partial_entries, expected_entries);
    std::fs::remove_file(&ledger).unwrap();
    assert_eq!(get(&hub, &cookie, &path)["history"]["status"], "missing");
    std::fs::create_dir(&ledger).unwrap();
    assert_eq!(
        get(&hub, &cookie, &path)["history"]["status"],
        "unavailable"
    );
    assert_eq!(get(&hub, &cookie, "/api/overview")["ok"], true);
}

#[test]
fn fifo_ledger_keeps_owner_controls_and_restart_responsive_without_losing_events() {
    fn bounded(hub: &Hub, cookie: &str, method: &str, path: &str, body: &str) -> serde_json::Value {
        let mut socket = TcpStream::connect(("127.0.0.1", hub.port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(socket,"{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: {cookie}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",hub.port,body.len()).unwrap();
        let mut response = String::new();
        socket
            .read_to_string(&mut response)
            .expect("owner action blocked on nonregular ledger");
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200"), "{response}");
        json(body)
    }
    let dir = tempfile::tempdir().unwrap();
    let mut hub = start(dir.path(), "demo");
    let cookie = login(&hub);
    let (_, project) = post(&hub, &cookie, "/api/projects", r#"{"name":"FIFO history"}"#);
    let (_, ws) = post(
        &hub,
        &cookie,
        &format!(
            "/api/projects/{}/workstreams",
            project["project"]["id"].as_str().unwrap()
        ),
        r#"{"name":"Owner controls"}"#,
    );
    let id = ws["workstream"]["id"].as_str().unwrap();
    let ledger = ledger_file(dir.path());
    std::fs::remove_file(&ledger).unwrap();
    assert!(Command::new("mkfifo")
        .arg(&ledger)
        .status()
        .unwrap()
        .success());
    bounded(
        &hub,
        &cookie,
        "POST",
        &format!("/api/workstreams/{id}/priority"),
        r#"{"priority":"now"}"#,
    );
    assert_eq!(
        bounded(&hub, &cookie, "GET", "/api/overview", "")["workstreams"][0]["priority"],
        "now"
    );
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state_file(dir.path())).unwrap()).unwrap();
    assert!(state["ledger_outbox"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "priority_changed"));
    hub.child.kill().unwrap();
    hub.child.wait().unwrap();
    let mut hub = start(dir.path(), "demo");
    let cookie = login(&hub);
    assert_eq!(
        bounded(&hub, &cookie, "GET", "/api/overview", "")["workstreams"][0]["priority"],
        "now"
    );
    assert_eq!(
        bounded(
            &hub,
            &cookie,
            "GET",
            &format!("/api/workstreams/{id}/history"),
            ""
        )["history"]["status"],
        "unavailable"
    );
    hub.child.kill().unwrap();
    hub.child.wait().unwrap();
    std::fs::remove_file(&ledger).unwrap();
    let hub = start(dir.path(), "demo");
    let cookie = login(&hub);
    let history = bounded(
        &hub,
        &cookie,
        "GET",
        &format!("/api/workstreams/{id}/history"),
        "",
    );
    assert!(history["history"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["label"] == "Priority changed to now"));
}

fn host_view(h: &Hub, cookie: &str, id: &str) -> serde_json::Value {
    get(h, cookie, "/api/hosts")["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == id)
        .unwrap()
        .clone()
}

fn wait_until(what: &str, f: impl FnMut() -> bool) {
    wait_for_state(what, Duration::from_secs(20), f);
}

fn wait_host(h: &Hub, cookie: &str, what: &str, f: impl Fn(&serde_json::Value) -> bool) {
    wait_until(what, || f(&host_view(h, cookie, "linux")));
}

#[test]
fn stale_relay_pids_do_not_signal_an_unrelated_child() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = ChildGuard(Command::new("sleep").arg("30").spawn().unwrap());
    let pids = dir.path().join("pids");
    std::fs::write(&pids, child.id().to_string()).unwrap();
    cut_relays(&pids);
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        child.try_wait().unwrap().is_none(),
        "stale PID signalled an unrelated process"
    );
}

/// Cut every SSH connection the hub has opened so far.
fn cut_relays(pidfile: &std::path::Path) {
    for pid in std::fs::read_to_string(pidfile).unwrap_or_default().lines() {
        // A pidfile is historical evidence, not process identity. Refuse a PID
        // now occupied by anything other than this fixture's scoped relay.
        let command = Command::new("ps")
            .args(["-p", pid.trim(), "-o", "command="])
            .output()
            .unwrap();
        let command = String::from_utf8_lossy(&command.stdout);
        let fixture = pidfile.parent().unwrap().to_str().unwrap();
        if !command.contains(fixture)
            || !(command.contains(" relay --socket ") || command.contains("source-relay.py"))
        {
            continue;
        }
        Command::new("kill")
            .args(["-9", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .ok();
    }
}

fn remote_launch(h: &Hub, cookie: &str, ws: &str, cwd: &str) -> (u16, serde_json::Value) {
    post(
        h,
        cookie,
        &format!("/api/workstreams/{ws}/runs"),
        &serde_json::json!({"cwd": cwd, "host": "linux"}).to_string(),
    )
}

fn count(log: &std::path::Path, needle: &str) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains(needle))
        .count()
}

/// Observe for more than two 2-second monitor/wake cycles. A one-shot read
/// immediately after a reply cannot exclude work queued by that reply.
fn assert_call_counts_stay(log: &std::path::Path, expected: &[(&str, usize)]) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        for (needle, wanted) in expected {
            assert_eq!(
                count(log, needle),
                *wanted,
                "unexpected asynchronous {needle}"
            );
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn write_pane_snapshot(path: &std::path::Path, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    let mut staged = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    staged.write_all(bytes.as_ref())?;
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[test]
fn concurrent_snapshot_readers_only_see_complete_updates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("panes.json");
    let old = format!(r#"{{"panes":[],"label":"{}"}}"#, "a".repeat(256 * 1024));
    let new = format!(r#"{{"panes":[],"label":"{}"}}"#, "b".repeat(256 * 1024));
    write_pane_snapshot(&path, &old).unwrap();
    let start = std::sync::Barrier::new(2);
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            start.wait();
            for _ in 0..40 {
                write_pane_snapshot(&path, &new).unwrap();
                write_pane_snapshot(&path, &old).unwrap();
            }
            done.store(true, std::sync::atomic::Ordering::Release);
        });
        start.wait();
        loop {
            let bytes = std::fs::read(&path).unwrap();
            assert!(
                bytes == old.as_bytes() || bytes == new.as_bytes(),
                "reader observed a partial snapshot of {} bytes",
                bytes.len()
            );
            if done.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
        }
    });
}

/// Snapshot in which the launched pane `w1:p9` runs Claude Code.
fn launched_snapshot() -> &'static str {
    r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9","agent_status":"idle","agent":"claude","cwd":"/work"}]}}"#
}

/// A remote setup: spoke with its own fake Herdr log and snapshot.
struct Remote {
    spoke: Spoke,
    hub: Hub,
    cookie: String,
    spoke_log: std::path::PathBuf,
    panes: std::path::PathBuf,
    down: std::path::PathBuf,
    pids: std::path::PathBuf,
    // Stop child processes before removing their state and log files.
    _dir: tempfile::TempDir,
}

fn remote(spoke_env: &[(&str, &str)]) -> Remote {
    remote_with_hub_env(spoke_env, &[])
}
fn remote_with_hub_env(spoke_env: &[(&str, &str)], hub_env: &[(&str, &str)]) -> Remote {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let spoke_log = p.join("spoke-herdr.log");
    let panes = p.join("panes.json");
    let down = p.join("ssh-down");
    let pids = p.join("ssh-pids");
    write_pane_snapshot(&panes, launched_snapshot()).unwrap();
    let mut env = vec![
        ("FAKE_HERDR_LOG", spoke_log.to_str().unwrap()),
        ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
    ];
    env.extend_from_slice(spoke_env);
    let spoke = start_spoke(&p.join("spoke"), &env);
    let hub_log = p.join("hub-herdr.log");
    let mut environment = vec![
        ("FAKE_SSH_DOWN", down.to_str().unwrap()),
        ("FAKE_SSH_PIDFILE", pids.to_str().unwrap()),
        // The hub's own Herdr is a different, quiet one.
        ("FAKE_HERDR_LOG", hub_log.to_str().unwrap()),
    ];
    environment.extend_from_slice(hub_env);
    let hub = start_remote_hub(&p.join("hub"), &spoke, &environment);
    let cookie = login(&hub);
    Remote {
        _dir: dir,
        spoke,
        hub,
        cookie,
        spoke_log,
        panes,
        down,
        pids,
    }
}

#[test]
fn a_remote_launch_probes_the_exact_directory_it_launches() {
    // F2b #1: the preflight and the launch must name the same directory.
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let real = r._dir.path().to_str().unwrap().to_string();
    let (st, v) = remote_launch(&r.hub, &r.cookie, &ws, &format!("{real} "));
    assert_eq!(
        st, 400,
        "a trailing space must not probe the trimmed path: {v}"
    );
    assert!(
        v["error"].as_str().unwrap().contains(&format!("{real} ")),
        "{v}"
    );
    let (st, v) = remote_launch(&r.hub, &r.cookie, &ws, "relative/dir");
    assert_eq!(st, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("absolute"), "{v}");
    assert_eq!(count(&r.spoke_log, "tab create"), 0);
    assert_eq!(
        get(&r.hub, &r.cookie, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn a_launch_on_a_never_connected_host_reports_the_connection_failure() {
    // F2b #17: the connectivity reason, not "Herdr target is unverified".
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let down = p.join("ssh-down");
    std::fs::write(&down, "").unwrap();
    let spoke = start_spoke(&p.join("spoke"), &[]);
    let hub = start_remote_hub(
        &p.join("hub"),
        &spoke,
        &[("FAKE_SSH_DOWN", down.to_str().unwrap())],
    );
    let cookie = login(&hub);
    let ws = workstream(&hub, &cookie);
    let (st, v) = remote_launch(&hub, &cookie, &ws, p.to_str().unwrap());
    assert_eq!(st, 400, "{v}");
    let error = v["error"].as_str().unwrap();
    assert!(
        error.contains("not connected") && !error.contains("unverified"),
        "{v}"
    );
}

#[test]
fn a_remote_host_is_verified_and_a_run_launches_on_it() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected" && h["spoke_id"].is_string()
    });
    let host = host_view(&r.hub, &r.cookie, "linux");
    assert_eq!(host["target"], "fakehost");
    assert!(host["spoke_id"].as_str().unwrap().starts_with("spoke_"));
    assert_eq!(host["herdr_session"], "demo");
    assert_eq!(host["warning"], false);
    // The local host is listed too.
    assert_eq!(host_view(&r.hub, &r.cookie, "local")["state"], "connected");

    let ws = workstream(&r.hub, &r.cookie);
    // A connected spoke must reject a missing directory before creating a run.
    let (st, refused) = remote_launch(
        &r.hub,
        &r.cookie,
        &ws,
        r._dir.path().join("missing").to_str().unwrap(),
    );
    assert_eq!(st, 400, "{refused}");
    assert_eq!(count(&r.spoke_log, "tab create"), 0);
    assert_eq!(
        get(&r.hub, &r.cookie, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let (st, v) = remote_launch(&r.hub, &r.cookie, &ws, r._dir.path().to_str().unwrap());
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["run"]["host"], "linux");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("the run to start", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "running"
    });

    let run = run_view(&r.hub, &r.cookie, &id);
    assert_eq!(run["pane_id"], "w1:p9");
    assert_eq!(run["verification"]["state"], "verified", "{run}");
    assert_eq!(run["verification"]["controls"][0], "focus");
    // The tab was made and Claude started by the spoke's Herdr, once.
    assert_eq!(count(&r.spoke_log, "tab create"), 1);
    assert_eq!(count(&r.spoke_log, &format!("agent start {id}")), 1);
    assert_eq!(count(&r._dir.path().join("hub-herdr.log"), "tab create"), 0);
    // Remote grouping goes through the spoke's workspace operations: the spoke's
    // Herdr created the workspace and nothing reached the hub's own Herdr.
    assert!(
        !run["detail"]
            .as_str()
            .unwrap()
            .contains("workspace grouping skipped"),
        "{run}"
    );
    assert_eq!(count(&r.spoke_log, "workspace create --cwd"), 1);
    assert_eq!(
        count(&r._dir.path().join("hub-herdr.log"), "workspace create"),
        0
    );
    assert_eq!(host_view(&r.hub, &r.cookie, "linux")["affected_runs"], 1);
    // Focus goes through the spoke.
    let (st, _) = post(&r.hub, &r.cookie, &format!("/api/runs/{id}/focus"), "");
    assert_eq!(st, 200);
    assert_eq!(count(&r.spoke_log, "agent focus w1:p9"), 1);
}

#[test]
fn an_unreachable_host_warns_once_per_outage_and_keeps_last_known_state() {
    let mut r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (_, v) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("the run to start", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "running"
    });

    // Cut the link and refuse reconnects.
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "the reconnect to be refused", |h| {
        h["state"] == "unreachable" && h["detail"].as_str().unwrap().contains("refused")
    });
    let host = host_view(&r.hub, &r.cookie, "linux");
    assert_eq!(host["warning"], true);
    assert_eq!(host["affected_runs"], 1);
    let outage = host["outage"].as_u64().unwrap();

    // The run keeps its last-known state with controls off, and refuses focus.
    let run = run_view(&r.hub, &r.cookie, &id);
    assert_eq!(run["status"], "running");
    assert_eq!(run["verification"]["state"], "unchecked");
    assert_eq!(run["verification"]["controls"].as_array().unwrap().len(), 0);
    let (st, e) = post(&r.hub, &r.cookie, &format!("/api/runs/{id}/focus"), "");
    assert_ne!(st, 200, "{e}");
    // A new launch is refused outright and creates no run.
    let (st, e) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    assert_ne!(st, 200);
    assert!(
        e["error"].as_str().unwrap().contains("not connected"),
        "{e}"
    );
    assert_eq!(count(&r.spoke_log, "tab create"), 1);

    // Dismissing clears the warning for this outage, and polling does not bring it back.
    let (st, _) = post(
        &r.hub,
        &r.cookie,
        "/api/hosts/linux/dismiss",
        &serde_json::json!({"outage":outage}).to_string(),
    );
    assert_eq!(st, 200);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        assert_eq!(host_view(&r.hub, &r.cookie, "linux")["warning"], false);
        std::thread::sleep(Duration::from_millis(100));
    }
    let host = host_view(&r.hub, &r.cookie, "linux");
    assert_eq!(host["state"], "unreachable");
    assert_eq!(host["warning"], false);
    assert_eq!(host["outage"].as_u64().unwrap(), outage);
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();
    r.hub = start_remote_hub(
        &r._dir.path().join("hub"),
        &r.spoke,
        &[
            ("FAKE_SSH_DOWN", r.down.to_str().unwrap()),
            ("FAKE_SSH_PIDFILE", r.pids.to_str().unwrap()),
        ],
    );
    r.cookie = login(&r.hub);
    wait_host(&r.hub, &r.cookie, "same outage after hub restart", |h| {
        h["state"] == "unreachable"
    });
    let after = host_view(&r.hub, &r.cookie, "linux");
    assert_eq!(after["warning"], false);
    assert_eq!(after["outage"], outage);

    // Reconnecting ends the outage, restores controls, and the run is verified again.
    std::fs::remove_file(&r.down).unwrap();
    wait_host(&r.hub, &r.cookie, "the host to reconnect", |h| {
        h["state"] == "connected"
    });
    assert_eq!(host_view(&r.hub, &r.cookie, "linux")["warning"], false);
    assert_eq!(
        run_view(&r.hub, &r.cookie, &id)["verification"]["state"],
        "verified"
    );

    // A second outage is a new one and warns again.
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "the second outage", |h| {
        h["state"] == "unreachable"
    });
    let host = host_view(&r.hub, &r.cookie, "linux");
    assert_eq!(host["warning"], true);
    assert!(host["outage"].as_u64().unwrap() > outage);
}

#[test]
fn a_launch_whose_reply_is_lost_is_reconciled_without_a_second_launch() {
    // Creating the tab takes 3s on the spoke; the link is cut meanwhile.
    let r = remote(&[("FAKE_HERDR_TAB_DELAY", "3")]);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (_, v) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("the spoke to start creating the tab", || {
        count(&r.spoke_log, "tab create") == 1
    });
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);

    // The hub cannot know the outcome: unknown, not failed, and not retried.
    wait_until("the run to be marked unknown", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "unknown"
    });
    let run = run_view(&r.hub, &r.cookie, &id);
    assert!(run["detail"].as_str().unwrap().contains("unknown"), "{run}");
    // Claude Code is not running in the new tab yet, as far as Herdr says.
    write_pane_snapshot(
        &r.panes,
        r#"{"result":{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","tab_id":"w1:t9"}]}}"#,
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(3500)); // the spoke finishes and journals

    std::fs::remove_file(&r.down).unwrap();
    wait_until("the run to be reconciled with its pane", || {
        let run = run_view(&r.hub, &r.cookie, &id);
        run["pane_id"] == "w1:p9" && run["status"] == "unknown"
    });
    let run = run_view(&r.hub, &r.cookie, &id);
    assert!(
        run["detail"]
            .as_str()
            .unwrap()
            .contains("will not start it again"),
        "{run}"
    );

    // A manually started Claude in that terminal is not our unrecorded start.
    write_pane_snapshot(&r.panes, launched_snapshot()).unwrap();
    assert_call_counts_stay(&r.spoke_log, &[("tab create", 1), ("agent start", 0)]);
    assert_eq!(run_view(&r.hub, &r.cookie, &id)["status"], "unknown");
    // Throughout, exactly one tab was created and Claude was never started by a retry.
    assert_eq!(count(&r.spoke_log, "tab create"), 1);
    assert_eq!(count(&r.spoke_log, "agent start"), 0);
}

#[test]
fn a_launch_refused_before_sending_is_confirmed_as_not_launched() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "the host to go unreachable", |h| {
        h["state"] == "unreachable"
    });
    let (st, e) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    assert_ne!(st, 200);
    assert!(e["error"]
        .as_str()
        .unwrap()
        .contains("nothing was launched"));
    assert!(get(&r.hub, &r.cookie, "/api/run-summaries/v1")["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(count(&r.spoke_log, "tab create"), 0);
}

#[test]
fn a_different_spoke_at_the_same_target_is_refused_until_the_owner_rebinds() {
    let mut r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected"
    });
    let first = host_view(&r.hub, &r.cookie, "linux")["spoke_id"]
        .as_str()
        .unwrap()
        .to_string();

    let prior_ws = workstream(&r.hub, &r.cookie);
    let (_, prior) = remote_launch(&r.hub, &r.cookie, &prior_ws, "/tmp");
    let prior_id = prior["run"]["id"].as_str().unwrap().to_string();
    wait_until("prior run ready", || {
        run_view(&r.hub, &r.cookie, &prior_id)["status"] == "running"
    });

    // Replace the spoke with a fresh one (new state dir, so a new identity).
    r.spoke.child.kill().unwrap();
    r.spoke.child.wait().unwrap();
    let new_dir = r._dir.path().join("spoke2");
    std::fs::create_dir_all(&new_dir).unwrap();
    let second_authentication = synthetic_authentication();
    let mut second = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["spoke", "--state-dir"])
            .arg(&new_dir)
            .arg("--socket")
            .arg(&r.spoke.socket)
            .args(["--herdr-session", "demo", "--herdr-bin", FAKE_HERDR])
            .env("FAKE_HERDR_PANES", &r.panes)
            .env("FAKE_HERDR_LOG", &r.spoke_log)
            .env(
                "PATH",
                synthetic_authentication_path(second_authentication.path(), &[]),
            )
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "the identity mismatch", |h| {
        h["state"] == "identity_mismatch"
    });
    let host = host_view(&r.hub, &r.cookie, "linux");
    assert_eq!(host["warning"], true);
    assert!(
        host["detail"].as_str().unwrap().contains("Rebind"),
        "{host}"
    );
    assert_ne!(host["spoke_id"].as_str().unwrap(), first);
    // Control stays off.
    let ws = workstream(&r.hub, &r.cookie);
    let (st, _) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    assert_ne!(st, 200);

    // An explicit rebind trusts the new spoke.
    let (st, _) = post(
        &r.hub,
        &r.cookie,
        "/api/hosts/linux/rebind",
        &serde_json::json!({"spoke_id":host["spoke_id"]}).to_string(),
    );
    assert_eq!(st, 200);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected"
    });
    let bound = host_view(&r.hub, &r.cookie, "linux")["spoke_id"].clone();
    let old_view = run_view(&r.hub, &r.cookie, &prior_id);
    assert!(
        old_view["verification"]["reason"]
            .as_str()
            .unwrap()
            .contains("different or unverified spoke"),
        "{old_view}"
    );
    assert_ne!(bound, first.as_str());
    assert!(
        run_view(&r.hub, &r.cookie, &prior_id)["verification"]["controls"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        post(
            &r.hub,
            &r.cookie,
            &format!("/api/runs/{prior_id}/focus"),
            ""
        )
        .0,
        400
    );
    assert_eq!(host_view(&r.hub, &r.cookie, "linux")["affected_runs"], 0);

    // The binding is saved with the hub's state.
    let state = std::fs::read_to_string(r._dir.path().join("hub/state/state.json")).unwrap();
    let state = json(&state);
    let host = state["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == "linux")
        .unwrap();
    assert_eq!(
        host["spoke_id"], bound,
        "rebind did not persist the authoritative pin"
    );
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();
    r.hub = start_remote_hub(
        &r._dir.path().join("hub"),
        &r.spoke,
        &[("FAKE_SSH_PIDFILE", r.pids.to_str().unwrap())],
    );
    r.cookie = login(&r.hub);
    wait_host(&r.hub, &r.cookie, "rebound identity after restart", |h| {
        h["state"] == "connected" && h["spoke_id"] == bound
    });
    second.kill().ok();
    second.wait().ok();
}

#[test]
fn a_missing_spoke_is_reported_not_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let spoke = Spoke {
        _authentication: None,
        child: ChildGuard(Command::new("sleep").arg("60").spawn().unwrap()),
        socket: dir.path().join("none.sock"),
    };
    let h = start_remote_hub(&dir.path().join("hub"), &spoke, &[]);
    let cookie = login(&h);
    wait_host(&h, &cookie, "the host to be reported", |h| {
        h["state"] == "unreachable"
    });
    let host = host_view(&h, &cookie, "linux");
    assert!(host["detail"].as_str().unwrap().contains("spoke"), "{host}");
    assert_eq!(host["warning"], true);
}

fn test_link(
    spoke: &Spoke,
    pinned: &str,
    displayed: &str,
    session: &str,
    state: drover::host::HostState,
) -> std::sync::Arc<drover::host::Link> {
    use drover::host::*;
    let cfg = RemoteConfig {
        id: "linux".into(),
        target: "fakehost".into(),
        ssh_bin: FAKE_SSH.into(),
        remote_drover: env!("CARGO_BIN_EXE_drover").into(),
        spoke_socket: Some(spoke.socket.to_string_lossy().into_owned()),
    };
    let status = LinkStatus {
        herdr_target: None,
        state,
        detail: String::new(),
        spoke_id: Some(displayed.into()),
        herdr_session: Some(session.into()),
        last_seen_ms: None,
        down_since_ms: Some(1),
        outage: 1,
        dismissed_outage: None,
    };
    Link::new(
        cfg,
        Some(pinned.into()),
        Some(status),
        Box::new(|_| Ok(())),
        Box::new(|_| Ok(())),
    )
}
#[test]
fn reconnect_checks_actual_server_session_before_transmitting_a_control() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let env = [("FAKE_HERDR_LOG", log.to_str().unwrap())];
    let mut spoke = start_spoke(dir.path(), &env);
    let hello = spoke_rpc(&spoke, serde_json::json!({"op":"hello"}));
    let pin = hello["data"]["spoke_id"].as_str().unwrap().to_owned();
    let link = test_link(
        &spoke,
        &pin,
        &pin,
        "demo",
        drover::host::HostState::Connected,
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(rt.block_on(link.ping()));
    spoke.child.kill().unwrap();
    spoke.child.wait().unwrap();
    let _replacement = start_spoke_session(dir.path(), &env, "replacement-session");
    let result = rt.block_on(drover::host::Herdr::Remote(link).focus_pane(
        "w1:p9",
        drover::host::RequestIdentity {
            target: None,
            id: "focus",
            spoke: Some(&pin),
            session: "demo",
        },
    ));
    assert!(result.is_err());
    assert_eq!(count(&log, "agent focus"), 0);
}

#[test]
fn rebind_does_not_trust_a_different_next_responder() {
    let dir = tempfile::tempdir().unwrap();
    let spoke = start_spoke(dir.path(), &[]);
    let link = test_link(
        &spoke,
        "original-spoke",
        "displayed-spoke",
        "demo",
        drover::host::HostState::IdentityMismatch,
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(rt.block_on(link.rebind("displayed-spoke")).is_err());
    assert_eq!(link.pinned().as_deref(), Some("original-spoke"));
}
#[test]
fn deletion_retires_remote_capabilities_after_durable_commit_and_reconciles_lost_ack() {
    let fault = tempfile::tempdir().unwrap();
    let drop_reply = fault.path().join("drop-retirement");
    std::fs::write(&drop_reply, "drop").unwrap();
    let r = remote_with_hub_env(
        &[],
        &[("FAKE_SSH_RETIRE_DROP", drop_reply.to_str().unwrap())],
    );
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    let ws = workstream(&r.hub, &r.cookie);
    let (_, v) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("remote ready", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "running"
    });
    let config = r._dir.path().join("spoke/mcp").join(format!("{id}.json"));
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    std::fs::write(&r.panes, r#"{"result":{"panes":[]}}"#).unwrap();
    let (status, body) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/runs/{id}/archive"),
        r#"{"anyway":true}"#,
    );
    assert_eq!(status, 200, "{body}");
    let target = serde_json::json!({"kind":"run","id":id});
    let (status, body) = post(
        &r.hub,
        &r.cookie,
        "/api/deletions/preview",
        &serde_json::json!({"target":target}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let preview = body["deletion_preview"].clone();
    let hub_state = r._dir.path().join("hub/state/state.json");
    let before = json(&std::fs::read_to_string(&hub_state).unwrap());
    // A failed hub save must preserve both the run and its remote capability.
    let fail = hub_state.with_extension("json.tmp");
    std::fs::create_dir(&fail).unwrap();
    let (status, _) = post(
        &r.hub,
        &r.cookie,
        "/api/deletions",
        &serde_json::json!({"expected":preview,"confirmation":preview["confirmation"]}).to_string(),
    );
    assert_ne!(status, 200);
    std::fs::remove_dir(&fail).unwrap();
    let unchanged = json(&std::fs::read_to_string(&hub_state).unwrap());
    assert_eq!(unchanged["runs"], before["runs"]);
    let (error, message) = mcp.tool(
        "drover_report_status",
        serde_json::json!({"message":"still registered"}),
    );
    assert!(!error, "{message}");
    wait_until("accepted report imported before preview", || {
        run_view(&r.hub, &r.cookie, &id)["reported_status"] == "still registered"
    });
    // Re-preview because the accepted status report can change the frozen run.
    let (status, body) = post(
        &r.hub,
        &r.cookie,
        "/api/deletions/preview",
        &serde_json::json!({"target":target}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let preview = body["deletion_preview"].clone();
    let (status, body) = post(
        &r.hub,
        &r.cookie,
        "/api/deletions",
        &serde_json::json!({"expected":preview,"confirmation":preview["confirmation"]}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    wait_until("durable remote retirement with lost reply", || {
        drop_reply.with_extension("observed").exists()
            || std::path::PathBuf::from(format!("{}.observed", drop_reply.display())).exists()
    });
    let state = json(&std::fs::read_to_string(&hub_state).unwrap());
    assert!(state["retired_runs"][&id]["remote_pending"]
        .as_bool()
        .unwrap());
    assert!(state["runs"].as_array().unwrap().is_empty());
    let (error, message) = mcp.tool(
        "drover_report_status",
        serde_json::json!({"message":"deleted private payload"}),
    );
    assert!(error, "{message}");
    assert!(message.contains("capability"), "{message}");
    std::fs::remove_file(&r.down).unwrap();
    wait_until("retirement acknowledgment reconciled", || {
        json(&std::fs::read_to_string(&hub_state).unwrap())["retired_runs"][&id]["remote_pending"]
            == false
    });
    let state = json(&std::fs::read_to_string(&hub_state).unwrap());
    assert!(state["runs"].as_array().unwrap().is_empty());
    assert!(!state.to_string().contains("deleted private payload"));
    let remote_state =
        json(&std::fs::read_to_string(r._dir.path().join("spoke/agent-state.json")).unwrap());
    assert!(remote_state["channels"].get(&id).is_none());
    assert!(remote_state["outbox"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["run_id"] != id));
}

#[test]
fn remote_mcp_reports_and_questions_queue_offline_replay_once_and_deliver_answers() {
    let mut r = remote(&[]);
    let mut snapshot = json(launched_snapshot());
    snapshot["result"]["panes"][0]["agent_session"] = serde_json::json!("remote-conversation");
    write_pane_snapshot(&r.panes, snapshot.to_string()).unwrap();
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    let ws = workstream(&r.hub, &r.cookie);
    let (_, v) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("remote ready", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "running"
    });
    let config = r._dir.path().join("spoke/mcp").join(format!("{id}.json"));
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "offline", |h| {
        h["state"] == "unreachable"
    });
    let (error, message) = mcp.tool(
        "drover_report_status",
        serde_json::json!({"message":"offline status"}),
    );
    assert!(!error, "{message}");
    assert!(message.contains("execution host"));
    let (error, message) = mcp.tool(
        "drover_ask_question",
        serde_json::json!({"question":"Offline choice?","choices":["blue","red"],"wait_seconds":0}),
    );
    assert!(!error, "{message}");
    assert!(message.contains("queued locally"));
    assert!(questions(&r.hub, &r.cookie).as_array().unwrap().is_empty());
    let data =
        json(&std::fs::read_to_string(r._dir.path().join("spoke/agent-state.json")).unwrap());
    let qid = data["questions"][0]["id"].as_str().unwrap().to_string();
    let event_ids: Vec<_> = data["outbox"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].clone())
        .collect();
    drop(mcp);
    r.spoke.child.kill().unwrap();
    r.spoke.child.wait().unwrap();
    r.spoke = start_spoke(
        &r._dir.path().join("spoke"),
        &[
            ("FAKE_HERDR_PANES", r.panes.to_str().unwrap()),
            ("FAKE_HERDR_LOG", r.spoke_log.to_str().unwrap()),
        ],
    );
    let recovered =
        json(&std::fs::read_to_string(r._dir.path().join("spoke/agent-state.json")).unwrap());
    assert_eq!(recovered["questions"][0]["id"], qid);
    assert_eq!(
        recovered["outbox"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].clone())
            .collect::<Vec<_>>(),
        event_ids
    );
    std::fs::remove_file(&r.down).unwrap();
    wait_until("question replay", || {
        questions(&r.hub, &r.cookie)
            .as_array()
            .unwrap()
            .iter()
            .any(|q| q["id"] == qid)
    });
    wait_until("status replay", || {
        run_view(&r.hub, &r.cookie, &id)["reported_status"] == "offline status"
    });
    std::thread::sleep(Duration::from_millis(2200));
    assert_eq!(
        questions(&r.hub, &r.cookie)
            .as_array()
            .unwrap()
            .iter()
            .filter(|q| q["id"] == qid)
            .count(),
        1
    );
    assert_eq!(
        post(
            &r.hub,
            &r.cookie,
            &format!("/api/questions/{qid}/answer"),
            r#"{"answer":"blue"}"#
        )
        .0,
        200
    );
    wait_until("verified remote wake", || {
        count(&r.spoke_log, "agent prompt") == 1
    });
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    let (error, answer) = mcp.tool("drover_get_answer", serde_json::json!({"question_id":qid}));
    assert!(!error && answer.contains("blue"), "{answer}");
    wait_until("delivery replay", || {
        questions(&r.hub, &r.cookie)[0]["status"] == "delivered"
    });
    assert_eq!(count(&r.spoke_log, "agent prompt"), 1);
}

#[test]
fn remote_sync_progresses_after_large_answer_history_and_event_backlog() {
    let mut r = remote(&[]);
    let mut snapshot = json(launched_snapshot());
    snapshot["result"]["panes"][0]["agent_session"] = serde_json::json!("remote-conversation");
    write_pane_snapshot(&r.panes, snapshot.to_string()).unwrap();
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    let ws = workstream(&r.hub, &r.cookie);
    let (_, launched) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = launched["run"]["id"].as_str().unwrap().to_string();
    wait_until("ready", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "running"
    });
    let ready_run = run_view(&r.hub, &r.cookie, &id);
    let base = r._dir.path().to_path_buf();
    let config = base.join("spoke/mcp").join(format!("{id}.json"));
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    let (error, message) = mcp.tool(
        "drover_ask_question",
        serde_json::json!({"question":"Seed synthetic history?","wait_seconds":0}),
    );
    assert!(!error, "{message}");
    wait_until("seed import", || {
        !questions(&r.hub, &r.cookie).as_array().unwrap().is_empty()
    });
    drop(mcp);
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();
    r.spoke.child.kill().unwrap();
    r.spoke.child.wait().unwrap();
    cut_relays(&r.pids);
    // Seed durable synthetic history while both processes are stopped. More
    // than one MiB of saved answers and unacknowledged events must cross the
    // same real hub/spoke protocol without exceeding any individual frame.
    let remote_path = base.join("spoke/agent-state.json");
    let hub_path = base.join("hub/state/state.json");
    let mut remote = json(&std::fs::read_to_string(&remote_path).unwrap());
    let mut hub = json(&std::fs::read_to_string(&hub_path).unwrap());
    let template = remote["questions"][0].clone();
    let history: Vec<_> = (0..300)
        .map(|n| {
            let mut q = template.clone();
            q["id"] = serde_json::json!(format!("history_{n}"));
            q["answer"] = serde_json::json!("a".repeat(4000));
            q["status"] = serde_json::json!("delivered");
            q["wake_outcome"] = serde_json::json!("submitted");
            q
        })
        .collect();
    assert!(serde_json::to_vec(&history).unwrap().len() > 1 << 20);
    remote["questions"] = serde_json::json!(history);
    hub["questions"] = remote["questions"].clone();
    hub["remote_answer_receipts"] = serde_json::json!([]);
    hub["remote_sync_cursors"] = serde_json::json!({});
    let mut events = vec![
        serde_json::json!({"id":"retained-unknown","sequence":1,"run_id":"unknown-run","emitted_ms":1,"payload":{"kind":"status","message":"retain me"},"instance":null}),
    ];
    for n in 0..300 {
        events.push(serde_json::json!({"id":format!("backlog_{n}"),"sequence":n+2,"run_id":id,"emitted_ms":n+2,"payload":{"kind":"status","message":format!("backlog {n} {}", "x".repeat(3900))},"instance":{"pane_id":"w1:p9","terminal_id":ready_run["terminal_id"],"agent_session":"remote-conversation"}}));
    }
    assert!(serde_json::to_vec(&events).unwrap().len() > 1 << 20);
    remote["outbox"] = serde_json::json!(events);
    remote["next_sequence"] = serde_json::json!(301);
    std::fs::write(&remote_path, remote.to_string()).unwrap();
    std::fs::write(&hub_path, hub.to_string()).unwrap();
    r.spoke = start_spoke(
        &base.join("spoke"),
        &[
            ("FAKE_HERDR_PANES", r.panes.to_str().unwrap()),
            ("FAKE_HERDR_LOG", r.spoke_log.to_str().unwrap()),
        ],
    );
    let start_hub = |spoke: &Spoke| {
        start_remote_hub(
            &base.join("hub"),
            spoke,
            &[
                ("FAKE_SSH_DOWN", r.down.to_str().unwrap()),
                ("FAKE_SSH_PIDFILE", r.pids.to_str().unwrap()),
            ],
        )
    };
    r.hub = start_hub(&r.spoke);
    r.cookie = login(&r.hub);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let state = json(&std::fs::read_to_string(&hub_path).unwrap());
        if state["remote_answer_receipts"].as_array().unwrap().len() == 300
            && run_view(&r.hub, &r.cookie, &id)["reported_status"]
                .as_str()
                .unwrap_or("")
                .starts_with("backlog 299 ")
        {
            break;
        }
        assert!(Instant::now() < deadline, "bounded history replay failed");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(questions(&r.hub, &r.cookie).as_array().unwrap().len(), 300);
    let pending = json(&std::fs::read_to_string(&remote_path).unwrap());
    assert!(pending["outbox"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["id"] == "retained-unknown"));
    // Receipt retirement survives a hub restart, and a later question still
    // imports, receives its new owner answer, and acknowledges delivery.
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();
    r.hub = start_hub(&r.spoke);
    r.cookie = login(&r.hub);
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    let (error, message) = mcp.tool("drover_ask_question", serde_json::json!({"question":"After cumulative history?","choices":["blue"],"wait_seconds":0}));
    assert!(!error, "{message}");
    wait_until("new question after history", || {
        questions(&r.hub, &r.cookie).as_array().unwrap().len() == 301
    });
    let qs = questions(&r.hub, &r.cookie);
    let q = qs
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["text"] == "After cumulative history?")
        .unwrap();
    let qid = q["id"].as_str().unwrap();
    assert_eq!(
        post(
            &r.hub,
            &r.cookie,
            &format!("/api/questions/{qid}/answer"),
            r#"{"answer":"blue"}"#
        )
        .0,
        200
    );
    wait_until("new receipt after history", || {
        json(&std::fs::read_to_string(&hub_path).unwrap())["remote_answer_receipts"]
            .as_array()
            .unwrap()
            .len()
            == 301
    });
    let (error, result) = mcp.tool("drover_get_answer", serde_json::json!({"question_id":qid}));
    assert!(!error && result.contains("blue"), "{result}");
}

#[test]
fn remote_workflow_preview_and_confirmation_use_the_selected_execution_host() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    let ws = workstream(&r.hub, &r.cookie);
    let overview = get(&r.hub, &r.cookie, "/api/overview");
    let pid = overview["projects"][0]["id"].as_str().unwrap();
    let checkout = r._dir.path().join("checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    assert_eq!(
        post(
            &r.hub,
            &r.cookie,
            &format!("/api/projects/{pid}/execution"),
            &serde_json::json!({"default_host":"linux","checkouts":{"linux":checkout}}).to_string()
        )
        .0,
        200
    );
    let (_, workflow) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/projects/{pid}/workflows"),
        r#"{"name":"Remote review","instructions":"Read the remote checkout","cli":"claude","host":"linux"}"#,
    );
    let options =
        serde_json::json!({"workflow_id":workflow["workflow"]["id"],"prompt":"Report findings"});
    let (status, preview) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/workstreams/{ws}/preview"),
        &options.to_string(),
    );
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["preview"]["host"], "linux");
    let body=serde_json::json!({"request_id":"remote-confirmation","options":options,"expected":preview["preview"]}).to_string();
    let (status, run) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/workstreams/{ws}/workflow-runs"),
        &body,
    );
    assert_eq!(status, 200, "{run}");
    let id = run["run"]["id"].as_str().unwrap();
    assert_eq!(run["run"]["host"], "linux");
    wait_until("remote workflow prompt", || {
        run_view(&r.hub, &r.cookie, id)["launch_prompt_outcome"] == "submitted"
    });
    let (_, again) = post(
        &r.hub,
        &r.cookie,
        &format!("/api/workstreams/{ws}/workflow-runs"),
        &body,
    );
    assert_eq!(again["run"]["id"], id);
    assert_eq!(count(&r.spoke_log, "agent prompt"), 1);
    assert_eq!(
        count(&r._dir.path().join("hub-herdr.log"), "agent prompt"),
        0
    );
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_host(&r.hub, &r.cookie, "offline", |h| {
        h["state"] == "unreachable"
    });
    assert_eq!(
        post(
            &r.hub,
            &r.cookie,
            &format!("/api/workstreams/{ws}/preview"),
            &options.to_string()
        )
        .0,
        400
    );
}

#[test]
fn normal_session_default_survives_restart_and_never_falls_back_from_an_override() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("herdr.log");
    let env = [
        ("FAKE_HERDR_ALLOW_SESSION", "default"),
        ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ("HERDR_SESSION", "inherited-other-session"),
        ("HERDR_SOCKET_PATH", "/not-the-configured-endpoint"),
    ];
    let hub = start_selection(dir.path(), None, FAKE_HERDR, &env, &[]);
    let cookie = login(&hub);
    assert_eq!(get(&hub, &cookie, "/api/panes")["herdr_session"], "default");
    let ws = workstream(&hub, &cookie);
    let (st, adopted) = post(
        &hub,
        &cookie,
        &format!("/api/workstreams/{ws}/adopt"),
        r#"{"pane_id":"w1:p1"}"#,
    );
    assert_eq!(st, 200, "{adopted}");
    let id = adopted["run"]["id"].as_str().unwrap();
    assert_eq!(
        run_view(&hub, &cookie, id)["verification"]["state"],
        "verified"
    );
    drop(hub);

    let hub = start_selection(dir.path(), None, FAKE_HERDR, &env, &[]);
    let cookie = login(&hub);
    assert_eq!(run_view(&hub, &cookie, id)["herdr_session"], "default");
    assert_eq!(
        post(&hub, &cookie, &format!("/api/runs/{id}/focus"), "").0,
        200
    );
    drop(hub);

    // Both selectors expose identical synthetic pane/terminal/conversation IDs.
    // The explicitly different server selection must still refuse old controls.
    let hub = start_selection(dir.path(), Some("demo"), FAKE_HERDR, &env, &[]);
    let cookie = login(&hub);
    assert_eq!(
        run_view(&hub, &cookie, id)["verification"]["state"],
        "unverified"
    );
    let before = count(&log, "agent focus");
    assert_eq!(
        post(&hub, &cookie, &format!("/api/runs/{id}/focus"), "").0,
        400
    );
    assert_eq!(count(&log, "agent focus"), before);
    drop(hub);

    let missing = start_selection(dir.path(), Some("unavailable-named"), FAKE_HERDR, &env, &[]);
    let cookie = login(&missing);
    assert_eq!(
        get(&missing, &cookie, "/api/panes")["error"]["kind"],
        "unavailable"
    );
    drop(missing);

    // An unavailable normal endpoint is also visible, rather than choosing demo.
    let unavailable = start_selection(dir.path(), None, FAKE_HERDR, &[], &[]);
    let cookie = login(&unavailable);
    assert_eq!(
        get(&unavailable, &cookie, "/api/panes")["error"]["kind"],
        "unavailable"
    );
}

#[test]
fn spoke_without_session_flag_uses_normal_endpoint_and_preserves_session_identity() {
    let dir = tempfile::tempdir().unwrap();
    let spoke_dir = dir.path().join("spoke");
    let hub_dir = dir.path().join("hub");
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"normal-remote","agent_status":"idle"}]}).to_string()).unwrap();
    let env = [
        ("FAKE_HERDR_ALLOW_SESSION", "default"),
        ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
    ];
    let spoke = start_spoke_selection(&spoke_dir, &env, None);
    let hub = start_remote_hub(&hub_dir, &spoke, &env);
    let cookie = login(&hub);
    wait_host(&hub, &cookie, "normal spoke", |v| v["state"] == "connected");
    assert_eq!(
        host_view(&hub, &cookie, "linux")["herdr_session"],
        "default"
    );
    let ws = workstream(&hub, &cookie);
    let (st, launched) = remote_launch(&hub, &cookie, &ws, "/tmp");
    assert_eq!(st, 200, "{launched}");
    let id = launched["run"]["id"].as_str().unwrap();
    wait_until("normal remote run", || {
        run_view(&hub, &cookie, id)["status"] == "running"
    });
    assert_eq!(run_view(&hub, &cookie, id)["herdr_session"], "default");
    drop(hub);
    drop(spoke);

    // Same durable spoke, different selected Herdr server with matching live IDs.
    let spoke = start_spoke_session(&spoke_dir, &env, "demo");
    let hub = start_remote_hub(&hub_dir, &spoke, &env);
    let cookie = login(&hub);
    wait_host(&hub, &cookie, "changed named session", |v| {
        v["state"] == "connected" && v["herdr_session"] == "demo"
    });
    assert_eq!(
        run_view(&hub, &cookie, id)["verification"]["state"],
        "unverified"
    );
    assert_eq!(
        post(&hub, &cookie, &format!("/api/runs/{id}/focus"), "").0,
        400
    );
}

#[test]
fn a_fifo_artifact_is_refused_without_holding_the_hub_store() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("document.fifo");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let (_, project) = post(&h, &cookie, "/api/projects", r#"{"name":"P"}"#);
    let project_id = project["project"]["id"].as_str().unwrap();
    let body=serde_json::json!({"scope":{"kind":"project","id":project_id},"reference":{"kind":"file","host":"local","path":fifo},"group":"doc"}).to_string();
    let port = h.port;
    let owner = cookie.clone();
    let (send, receive) = std::sync::mpsc::channel();
    let request = std::thread::spawn(move || {
        let response = req(
            port,
            "POST",
            "/api/artifacts/attach",
            &format!("127.0.0.1:{port}"),
            Some(&owner),
            Some(&body),
        );
        send.send(response).ok();
    });
    let response = match receive.recv_timeout(Duration::from_secs(2)) {
        Ok(response) => response,
        Err(error) => {
            drop(h);
            panic!("FIFO blocked hub request: {error}")
        }
    };
    request.join().unwrap();
    assert_eq!(response.0, 400);
    assert!(response.2.contains("regular file"));
    assert_eq!(
        req(
            h.port,
            "GET",
            "/api/overview",
            &format!("127.0.0.1:{}", h.port),
            Some(&cookie),
            None
        )
        .0,
        200
    );
}

// Synthetic Markdown sources only: these tests never touch the project's tracker.
fn planning_fixture(root: &std::path::Path) {
    std::fs::create_dir_all(root.join("issues")).unwrap();
    std::fs::write(
        root.join("map.md"),
        "# Synthetic map\n\n## Decisions so far\n",
    )
    .unwrap();
    for (n, status, extra) in [
        (1, "open", ""),
        (2, "open", ""),
        (3, "open", "Blocked by: 1\n"),
        (4, "claimed", ""),
        (5, "open", "Owner decision: yes\n"),
    ] {
        std::fs::write(root.join(format!("issues/{n:02}-ticket.md")),format!("# Synthetic ticket {n}\nType: build\nStatus: {status}\n{extra}\n## Demo\nSynthetic work only.\n")).unwrap();
    }
}
fn planning_project(h: &Hub, cookie: &str, root: &std::path::Path, host: &str) -> (String, String) {
    let (_, p) = post(h, cookie, "/api/projects", r#"{"name":"Planning fixture"}"#);
    let p = p["project"]["id"].as_str().unwrap().to_owned();
    let (_, w) = post(
        h,
        cookie,
        &format!("/api/projects/{p}/workstreams"),
        r#"{"name":"Source work"}"#,
    );
    let w = w["workstream"]["id"].as_str().unwrap().to_owned();
    let (status, v) = post(
        h,
        cookie,
        &format!("/api/projects/{p}/execution"),
        &serde_json::json!({"default_host":host,"checkouts":{host:root}}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    (p, w)
}
fn register_synthetic_map(h: &Hub, cookie: &str, p: &str, w: &str, host: &str) -> String {
    let (status, v) = post(
        h,
        cookie,
        &format!("/api/projects/{p}/maps"),
        &serde_json::json!({"host":host,"path":"map.md","workstream_id":w}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    assert!(v["map"]["unavailable"].is_null(), "{v}");
    v["map"]["id"].as_str().unwrap().to_owned()
}
fn map_preview(h: &Hub, cookie: &str, map: &str, ticket: u32) -> serde_json::Value {
    let (status, v) = post(
        h,
        cookie,
        "/api/source-launches/preview",
        &serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":ticket},"options":{}})
            .to_string(),
    );
    assert_eq!(status, 200, "{v}");
    v["source_preview"].clone()
}
// Exercise the installed command, not a generated prompt or an alternate claim API.
// Raw mode is deliberately available for policy/read-only assertions below.
fn wayfinder_command_raw(
    state: &std::path::Path,
    map: &str,
    ticket: u32,
    request: &str,
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_drover"))
        .arg("wayfinder")
        .arg("--state-dir")
        .arg(state)
        .arg("--request-id")
        .arg(request)
        .arg("--")
        .arg(map)
        .arg(ticket.to_string())
        .output()
        .unwrap()
}
fn owner_command_json(output: &std::process::Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "missing single command JSON document: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}
fn launch_confirmation_command(
    state: &std::path::Path,
    id: &str,
    launch_anyway: bool,
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
    command
        .arg("launch-confirmation")
        .arg(id)
        .arg("--state-dir")
        .arg(state);
    if launch_anyway {
        command.arg("--launch-anyway");
    }
    command.output().unwrap()
}
fn wayfinder_command(
    state: &std::path::Path,
    map: &str,
    ticket: u32,
    request: &str,
) -> (bool, serde_json::Value) {
    let output = wayfinder_command_raw(state, map, ticket, request);
    let value = owner_command_json(&output);
    // Existing positive scenarios explicitly consent to only the opaque result
    // of their original immutable Wayfinder request. Never resend Wayfinder or
    // reconstruct its source payload in order to obtain a launch.
    if !output.status.success()
        && matches!(
            value["authentication"]["status"].as_str(),
            Some("signed_in" | "unable_to_determine")
        )
    {
        if let Some(id) = value["confirmation_id"].as_str() {
            let reviewed = launch_confirmation_command(state, id, false);
            let review = owner_command_json(&reviewed);
            assert!(reviewed.status.success(), "{review}");
            assert_eq!(review["pending"], true);
            assert_eq!(review["confirmation_id"], id);
            let confirmed = launch_confirmation_command(state, id, true);
            let result = owner_command_json(&confirmed);
            return (confirmed.status.success(), result);
        }
    }
    (output.status.success(), value)
}

#[test]
fn wayfinder_authentication_preview_and_read_only_confirmation_never_claim_or_launch() {
    let checkout = tempfile::tempdir().unwrap();
    planning_fixture(checkout.path());
    let state = tempfile::tempdir().unwrap();
    let log = state.path().join("calls");
    let ticket = checkout.path().join("issues/01-ticket.md");
    let original = std::fs::read(&ticket).unwrap();
    let h = start_with(
        state.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_CLAIM_CHECK", ticket.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (p, w) = planning_project(&h, &cookie, checkout.path(), "local");
    let map = register_synthetic_map(&h, &cookie, &p, &w, "local");
    // First prove the owner CLI cannot turn a definitive negative into an
    // opaque confirmation or source claim. These are strict owned fixtures.
    let executable = h._authentication.path().join("claude");
    let normal = std::fs::read_to_string(&executable).unwrap();
    let signed_out = normal.replace(
        r#"claude:auth:status:2) printf '%s\n' '{"loggedIn":true,"authMethod":"claude.ai"}'; exit 0;;"#,
        r#"claude:auth:status:2) printf '%s\n' '{"loggedIn":false,"authMethod":"none"}'; exit 1;;"#,
    );
    assert_ne!(signed_out, normal);
    std::fs::write(&executable, signed_out).unwrap();
    let blocked = wayfinder_command_raw(state.path(), &map, 1, "command-signed-out");
    let refusal = owner_command_json(&blocked);
    assert!(!blocked.status.success(), "{refusal}");
    assert_eq!(refusal["authentication"]["status"], "signed_out");
    assert!(refusal["confirmation_id"].is_null());
    assert!(!String::from_utf8_lossy(&blocked.stderr).contains("--launch-anyway"));
    assert_eq!(std::fs::read(&ticket).unwrap(), original);
    assert!(get(&h, &cookie, "/api/run-summaries/v1")["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(count(&log, "tab create"), 0);
    assert_eq!(count(&log, "agent start"), 0);
    // A separate positive CLI contract retains the existing explicit-consent
    // demo; this image edit is not the post-login Re-check scenario.
    std::fs::write(&executable, normal).unwrap();
    let raw = wayfinder_command_raw(state.path(), &map, 1, "command-review-only");
    let challenge = owner_command_json(&raw);
    assert!(
        !raw.status.success(),
        "fresh command must wait for explicit owner consent: {challenge}"
    );
    assert_eq!(challenge["authentication"]["status"], "unable_to_determine");
    assert_eq!(challenge["preview"]["workstream_id"], w);
    assert_eq!(challenge["preview"]["host"], "local");
    assert!(String::from_utf8_lossy(&raw.stderr).contains("launch-confirmation"));
    let id = challenge["confirmation_id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    let read = launch_confirmation_command(state.path(), id, false);
    let pending = owner_command_json(&read);
    assert!(read.status.success(), "{pending}");
    assert_eq!(pending["pending"], true);
    assert_eq!(pending["confirmation_id"], id);
    let human = String::from_utf8_lossy(&read.stderr);
    assert!(
        human.contains("Workstream:")
            && human.contains(&w)
            && human.contains("Host: local")
            && human.contains("Exact initial task:")
    );
    assert!(human.contains(challenge["preview"]["final_prompt"].as_str().unwrap()));
    assert_eq!(
        std::fs::read(&ticket).unwrap(),
        original,
        "preview/read-only confirmation wrote the source claim"
    );
    assert!(!ticket.with_extension("md.observed").exists());
    assert!(get(&h, &cookie, "/api/run-summaries/v1")["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(count(&log, "tab create"), 0);
    assert_eq!(count(&log, "agent start"), 0);
    let admitted = launch_confirmation_command(state.path(), id, true);
    let result = owner_command_json(&admitted);
    assert!(admitted.status.success(), "{result}");
    let run = result["run"]["id"].as_str().unwrap();
    assert_eq!(result["run"]["source_request_id"], "command-review-only");
    wait_until("explicit command consent creates one tab", || {
        count(&log, "tab create") == 1
    });
    assert!(std::fs::read_to_string(&ticket)
        .unwrap()
        .contains("Drover claim: command-review-only"));
    let receipt = launch_confirmation_command(state.path(), id, false);
    assert!(receipt.status.success());
    assert_eq!(owner_command_json(&receipt)["run"]["id"], run);
    let replay = wayfinder_command_raw(state.path(), &map, 1, "command-review-only");
    assert!(replay.status.success());
    assert_eq!(owner_command_json(&replay)["run"]["id"], run);
    assert_eq!(
        get(&h, &cookie, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(count(&log, "tab create"), 1);
}

#[test]
fn owner_decision_ticket_dispatches_and_keeps_its_decision_item() {
    // Synthetic Markdown and a fake Herdr: no live agent or owner state.
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let log = state.path().join("calls");
    let panes = state.path().join("panes.json");
    std::fs::write(&panes,r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"owner-session","agent_status":"idle"}]}"#).unwrap();
    let h = start_with(
        state.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (p, w) = planning_project(&h, &cookie, root.path(), "local");
    let map = register_synthetic_map(&h, &cookie, &p, &w, "local");
    let ticket = |v: &serde_json::Value| {
        let found = v["planning"]["maps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == map.as_str())
            .unwrap()["snapshot"]["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["number"] == 5)
            .unwrap()
            .clone();
        found
    };
    let before = ticket(&get(&h, &cookie, "/api/planning"));
    assert!(before["decision_since_ms"].as_u64().is_some(), "{before}");
    let preview = map_preview(&h, &cookie, &map, 5);
    assert!(
        preview["settings"]["final_prompt"]
            .as_str()
            .unwrap()
            .contains("This ticket is an owner decision"),
        "{preview}"
    );
    let (ok, reply) = wayfinder_command(state.path(), &map, 5, "owner-decision-run");
    assert!(ok, "{reply}");
    let id = reply["run"]["id"].as_str().unwrap().to_owned();
    wait_until("owner-decision run running", || {
        run_view(&h, &cookie, &id)["status"] == "running"
    });
    let after = ticket(&get(&h, &cookie, "/api/planning"));
    assert_eq!(after["status"], "claimed", "{after}");
    assert_eq!(after["decision_since_ms"], before["decision_since_ms"]);
}

#[test]
fn wayfinder_command_dispatches_once_and_routes_questions_to_that_run() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    std::fs::write(
        root.path().join("issues/06-resolved.md"),
        "# Completed fixture\nType: task\nStatus: resolved\n",
    )
    .unwrap();
    let state = tempfile::tempdir().unwrap();
    let claim = root.path().join("issues/01-ticket.md");
    let log = state.path().join("calls");
    let panes = state.path().join("panes.json");
    std::fs::write(&panes,r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"command-session","agent_status":"idle"}]}"#).unwrap();
    let h = start_with(
        state.path(),
        "demo",
        &[
            ("FAKE_HERDR_CLAIM_CHECK", claim.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (p, w) = planning_project(&h, &cookie, root.path(), "local");
    let map = register_synthetic_map(&h, &cookie, &p, &w, "local");
    for ticket in [3, 4, 6, 99] {
        let (ok, reply) =
            wayfinder_command(state.path(), &map, ticket, &format!("refuse-{ticket}"));
        assert!(!ok, "{reply}");
        assert_eq!(
            get(&h, &cookie, "/api/run-summaries/v1")["runs"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }
    // Two owner requests race for one authoritative claim; one command wins.
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| wayfinder_command(state.path(), &map, 1, "command-first"));
        let second = scope.spawn(|| wayfinder_command(state.path(), &map, 1, "command-second"));
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|r| r.0).count(), 1, "{results:?}");
    let run = &results.iter().find(|r| r.0).unwrap().1["run"];
    let id = run["id"].as_str().unwrap();
    let request = run["source_request_id"].as_str().unwrap();
    wait_until("command run running", || {
        run_view(&h, &cookie, id)["status"] == "running"
    });
    assert!(claim.with_extension("md.observed").exists());
    let (ok, replay) = wayfinder_command(state.path(), &map, 1, request);
    assert!(ok, "{replay}");
    assert_eq!(replay["run"]["id"], id);
    assert!(!wayfinder_command(state.path(), &map, 2, request).0);
    wait_until("command worker initial task", || {
        run_view(&h, &cookie, id)["launch_prompt_outcome"] == "submitted"
    });
    let prompt_log = std::fs::read_to_string(&log).unwrap();
    assert!(prompt_log.contains(run["launch"]["final_prompt"].as_str().unwrap()));
    assert!(
        !prompt_log.contains("dispatched-worker context"),
        "task must not gain a hidden prefix"
    );
    let mut mcp = McpClient::from_config(
        state
            .path()
            .join(format!("state/mcp/{id}.json"))
            .to_str()
            .unwrap(),
    );
    assert_eq!(
        mcp.worker_context(),
        serde_json::json!({"run_id":id,"claim_id":request,"map_id":map,"ticket":1})
    );
    assert!(
        !mcp.tool(
            "drover_report_status",
            serde_json::json!({"message":"Synthetic command worker"})
        )
        .0
    );
    assert_eq!(
        run_view(&h, &cookie, id)["reported_status"],
        "Synthetic command worker"
    );
    let call = mcp.tool_send(
        "drover_ask_question",
        serde_json::json!({"question":"Choose synthetic direction","choices":["alpha","beta"]}),
    );
    let question = wait_for_question(&h, &cookie);
    assert_eq!(question["run_id"], id);
    let qid = question["id"].as_str().unwrap();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/questions/{qid}/answer"),
            r#"{"answer":"alpha"}"#
        )
        .0,
        200
    );
    let answer = mcp.recv();
    assert_eq!(answer["id"], call);
    assert!(answer.to_string().contains("alpha"));
    assert_eq!(
        get(&h, &cookie, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(log)
            .unwrap()
            .matches("tab create")
            .count(),
        1
    );
}

#[test]
fn wayfinder_command_failure_unknown_and_ambiguous_sources_keep_existing_guards() {
    for unknown in [false, true] {
        let outer = tempfile::tempdir().unwrap();
        let root = outer
            .path()
            .join(if unknown { "checkout" } else { "no-tab" });
        planning_fixture(&root);
        let state = tempfile::tempdir().unwrap();
        let env = if unknown {
            vec![("FAKE_HERDR_NOT_READY", "1")]
        } else {
            vec![]
        };
        let h = start_with(state.path(), "demo", &env);
        let c = login(&h);
        let (p, w) = planning_project(&h, &c, &root, "local");
        let map = register_synthetic_map(&h, &c, &p, &w, "local");
        let (ok, reply) = wayfinder_command(state.path(), &map, 1, "command-outcome");
        assert!(ok, "{reply}");
        let id = reply["run"]["id"].as_str().unwrap();
        wait_until("command launch outcome", || {
            run_view(&h, &c, id)["status"] == if unknown { "unknown" } else { "failed" }
        });
        wait_until("command claim outcome", || {
            std::fs::read_to_string(root.join("issues/01-ticket.md"))
                .unwrap()
                .contains(if unknown {
                    "Status: claimed"
                } else {
                    "Status: open"
                })
        });
        let (ok, replay) = wayfinder_command(state.path(), &map, 1, "command-outcome");
        assert!(ok, "{replay}");
        assert_eq!(replay["run"]["id"], id);
        assert!(std::fs::read_to_string(root.join("issues/04-ticket.md"))
            .unwrap()
            .contains("Status: claimed"));
        let other = outer.path().join("other");
        planning_fixture(&other);
        let (p2, w2) = planning_project(&h, &c, &other, "local");
        register_synthetic_map(&h, &c, &p2, &w2, "local");
        for ambiguous in ["map.md", "Synthetic map"] {
            let (ok, reply) = wayfinder_command(state.path(), ambiguous, 2, "ambiguous-command");
            assert!(!ok, "{reply}");
            assert!(
                reply.to_string().contains("ambiguous map identity"),
                "{reply}"
            );
        }
        assert!(!wayfinder_command(state.path(), "unregistered", 2, "missing-command").0);
        assert_eq!(
            get(&h, &c, "/api/run-summaries/v1")["runs"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
}

#[test]
fn a_held_remote_claim_does_not_block_local_confirmation_or_get_recovered_as_abandoned() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("local");
    let remote = dir.path().join("remote");
    planning_fixture(&local);
    planning_fixture(&remote);
    let hold = dir.path().join("claim-hold");
    std::fs::write(&hold, "").unwrap();
    let spoke = start_spoke(&dir.path().join("spoke"), &[]);
    let h = start_remote_hub(
        &dir.path().join("hub"),
        &spoke,
        &[("FAKE_SSH_CLAIM_HOLD", hold.to_str().unwrap())],
    );
    let cookie = login(&h);
    wait_host(&h, &cookie, "connected", |host| {
        host["state"] == "connected"
    });
    let (lp, lw) = planning_project(&h, &cookie, &local, "local");
    let (rp, rw) = planning_project(&h, &cookie, &remote, "linux");
    let lm = register_synthetic_map(&h, &cookie, &lp, &lw, "local");
    let rm = register_synthetic_map(&h, &cookie, &rp, &rw, "linux");
    let local_preview = map_preview(&h, &cookie, &lm, 1);
    let remote_preview = map_preview(&h, &cookie, &rm, 1);
    std::thread::scope(|scope| {
        let request =
            serde_json::json!({"request_id":"held-remote-host","expected":remote_preview})
                .to_string();
        let hub_ref = &h;
        let cookie_ref = &cookie;
        let slow = scope.spawn(move || post(hub_ref, cookie_ref, "/api/source-launches", &request));
        wait_until("remote claim reached its hold", || {
            hold.with_extension("observed").exists()
                || std::path::PathBuf::from(format!("{}.observed", hold.display())).exists()
        });
        let start = Instant::now();
        let fast = post(
            &h,
            &cookie,
            "/api/source-launches",
            &serde_json::json!({"request_id":"independent-local-host","expected":local_preview})
                .to_string(),
        );
        let elapsed = start.elapsed();
        std::thread::sleep(Duration::from_millis(5500));
        let runs = get(&h, &cookie, "/api/run-summaries/v1");
        let active = runs["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["source_request_id"] == "held-remote-host")
            .unwrap()
            .clone();
        std::fs::remove_file(&hold).unwrap();
        let slow = slow.join().unwrap();
        assert!(
            elapsed < Duration::from_secs(2),
            "remote claim blocked local confirmation for {elapsed:?}"
        );
        assert_eq!(fast.0, 200, "{}", fast.1);
        assert_eq!(slow.0, 200, "{}", slow.1);
        assert_eq!(
            active["source_stage"], "preparing",
            "active remote intent was recovered as abandoned: {active}"
        );
        assert_ne!(active["status"], "failed");
    });
}

#[test]
fn map_claim_precedes_launch_and_confirmations_replay_without_a_second_run() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let claim = root.path().join("issues/01-ticket.md");
    let log = state.path().join("calls");
    let panes = state.path().join("panes.json");
    write_pane_snapshot(&panes,r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"source-session","agent_status":"idle"}]}"#).unwrap();
    let h = start_with(
        state.path(),
        "demo",
        &[
            ("FAKE_HERDR_CLAIM_CHECK", claim.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (p, w) = planning_project(&h, &cookie, root.path(), "local");
    let map = register_synthetic_map(&h, &cookie, &p, &w, "local");
    let expected = map_preview(&h, &cookie, &map, 1);
    let body = serde_json::json!({"request_id":"map-confirmation","expected":expected}).to_string();
    let (status, v) = post(&h, &cookie, "/api/source-launches", &body);
    assert_eq!(status, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_owned();
    wait_until("source launch", || {
        run_view(&h, &cookie, &id)["status"] == "running"
    });
    assert!(claim.with_extension("md.observed").exists());
    assert!(std::fs::read_to_string(&claim)
        .unwrap()
        .contains("Drover claim: map-confirmation"));
    let (_, duplicate) = post(&h, &cookie, "/api/source-launches", &body);
    assert_eq!(duplicate["run"]["id"], id);
    wait_until("seed prompt", || {
        std::fs::read_to_string(&log)
            .unwrap()
            .contains("Invoke the Wayfinder skill")
    });
    let calls = std::fs::read_to_string(&log).unwrap();
    assert_eq!(calls.matches("tab create").count(), 1);
    assert!(calls.contains("exact ticket 01") && calls.contains("drover_ask_question"));
    assert_eq!(
        get(&h, &cookie, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/source-launches/preview",
            &serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":4},"options":{}})
                .to_string()
        )
        .0,
        400
    );
    let expected = map_preview(&h, &cookie, &map, 2);
    std::fs::write(
        root.path().join("issues/02-ticket.md"),
        "# External claim\nType: build\nStatus: claimed\n",
    )
    .unwrap();
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/source-launches",
            &serde_json::json!({"request_id":"stale","expected":expected}).to_string()
        )
        .0,
        400
    );
    assert_eq!(
        get(&h, &cookie, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    std::fs::remove_file(root.path().join("map.md")).unwrap();
    let (_, v) = post(&h, &cookie, &format!("/api/maps/{map}/refresh"), "{}");
    assert!(v["map"]["unavailable"].is_string());
    assert_eq!(v["map"]["snapshot"]["title"], "Synthetic map");
    assert_eq!(
        post(
            &h,
            &cookie,
            "/api/source-launches/preview",
            &serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":2},"options":{}})
                .to_string()
        )
        .0,
        400
    );
}
#[test]
fn map_definite_nonlaunch_releases_own_claim_but_unknown_launch_keeps_it() {
    for unknown in [false, true] {
        let outer = tempfile::tempdir().unwrap();
        let root = outer
            .path()
            .join(if unknown { "checkout" } else { "no-tab" });
        planning_fixture(&root);
        let state = tempfile::tempdir().unwrap();
        let env = if unknown {
            vec![("FAKE_HERDR_NOT_READY", "1")]
        } else {
            vec![]
        };
        let h = start_with(state.path(), "demo", &env);
        let c = login(&h);
        let (p, w) = planning_project(&h, &c, &root, "local");
        let map = register_synthetic_map(&h, &c, &p, &w, "local");
        let expected = map_preview(&h, &c, &map, 1);
        let (_, v) = post(
            &h,
            &c,
            "/api/source-launches",
            &serde_json::json!({"request_id":"failure-claim","expected":expected}).to_string(),
        );
        let id = v["run"]["id"].as_str().unwrap();
        wait_until("final launch outcome", || {
            run_view(&h, &c, id)["status"] == if unknown { "unknown" } else { "failed" }
        });
        if unknown {
            let deadline = Instant::now() + Duration::from_secs(6);
            loop {
                assert!(
                    std::fs::read_to_string(root.join("issues/01-ticket.md"))
                        .unwrap()
                        .contains("Status: claimed"),
                    "unknown launch claim released during a later sweep"
                );
                assert_eq!(run_view(&h, &c, id)["status"], "unknown");
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        } else {
            wait_until("matching claim released", || {
                std::fs::read_to_string(root.join("issues/01-ticket.md"))
                    .unwrap()
                    .contains("Status: open")
            });
        }
        assert!(std::fs::read_to_string(root.join("issues/04-ticket.md"))
            .unwrap()
            .contains("Status: claimed"));
    }
}
#[test]
fn document_sources_are_attachment_bound_and_preflight_access_before_launch() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("document.md");
    std::fs::write(
        &file,
        "# Proposal\nUse blue.\n\n## Open comments\nOwner: use green instead.\n",
    )
    .unwrap();
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let (status,_)=post(&h,&c,"/api/artifacts/attach",&serde_json::json!({"scope":{"kind":"workstream","id":w},"reference":{"kind":"file","host":"local","path":file},"group":"doc","title":"Proposal"}).to_string());
    assert_eq!(status, 200);
    let data = get(&h, &c, "/api/artifacts");
    let a = &data["artifact_data"]["attachments"][0];
    let attachment = a["id"].as_str().unwrap();
    let request = serde_json::json!({"kind":"document","attachment_id":attachment});
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/preview",
        &serde_json::json!({"request":request,"options":{}}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    let expected = v["source_preview"].clone();
    assert!(expected["settings"]["final_prompt"]
        .as_str()
        .unwrap()
        .contains("open threads"));
    assert_eq!(expected["settings"]["workstream_id"], w);
    post(
        &h,
        &c,
        &format!("/api/attachments/{attachment}/detach"),
        &serde_json::json!({"revision":a["revision"]}).to_string(),
    );
    assert_eq!(
        post(
            &h,
            &c,
            "/api/source-launches",
            &serde_json::json!({"request_id":"detached","expected":expected}).to_string()
        )
        .0,
        400
    );
    let (_,artifact)=post(&h,&c,"/api/artifacts/attach",&serde_json::json!({"scope":{"kind":"project","id":p},"reference":{"kind":"file","host":"local","path":file},"group":"doc"}).to_string());
    assert!(artifact["ok"].as_bool().unwrap());
    let data = get(&h, &c, "/api/artifacts");
    let a = data["artifact_data"]["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["scope"]["kind"] == "project")
        .unwrap();
    std::fs::remove_file(&file).unwrap();
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/preview",
        &serde_json::json!({"request":{"kind":"document","attachment_id":a["id"]},"options":{}})
            .to_string(),
    );
    assert_eq!(status, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("missing"));
    assert!(get(&h, &c, "/api/run-summaries/v1")["runs"]
        .as_array()
        .unwrap()
        .is_empty());
}
#[test]
fn remote_map_operations_claim_only_the_authoritative_spoke_checkout() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let spoke_dir = tempfile::tempdir().unwrap();
    let claim = root.path().join("issues/01-ticket.md");
    let spoke = start_spoke(
        spoke_dir.path(),
        &[("FAKE_HERDR_CLAIM_CHECK", claim.to_str().unwrap())],
    );
    let log = state.path().join("source-actions");
    let h = start_remote_hub(
        state.path(),
        &spoke,
        &[("FAKE_SSH_SOURCE_LOG", log.to_str().unwrap())],
    );
    let c = login(&h);
    wait_host(&h, &c, "spoke connected", |v| v["state"] == "connected");
    let (p, w) = planning_project(&h, &c, root.path(), "linux");
    let map = register_synthetic_map(&h, &c, &p, &w, "linux");
    let expected = map_preview(&h, &c, &map, 1);
    assert_eq!(expected["settings"]["host"], "linux");
    assert!(expected["execution_spoke_id"].is_string());
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches",
        &serde_json::json!({"request_id":"remote-map","expected":expected}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    assert!(std::fs::read_to_string(claim)
        .unwrap()
        .contains("Drover claim: remote-map"));
    let id = v["run"]["id"].as_str().unwrap();
    let config = spoke_dir.path().join(format!("mcp/{id}.json"));
    wait_until("remote generated worker MCP config", || {
        mcp_config_ready(&config)
    });
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    assert_eq!(
        mcp.worker_context(),
        serde_json::json!({"run_id":id,"claim_id":"remote-map","map_id":map,"ticket":1})
    );
    let actions = std::fs::read_to_string(log).unwrap_or_default();
    assert!(
        actions.lines().any(|action| action == "read_map"),
        "read_map did not cross the spoke relay: {actions}"
    );
    assert!(
        actions.lines().any(|action| action == "claim"),
        "claim did not cross the spoke relay: {actions}"
    );
}

#[test]
fn map_lost_remote_launch_ack_retains_claim_and_never_duplicates_after_restart() {
    let mut r = remote(&[("FAKE_HERDR_TAB_DELAY", "3")]);
    wait_host(&r.hub, &r.cookie, "remote map host", |v| {
        v["state"] == "connected"
    });
    let checkout = r._dir.path().join("map-checkout");
    planning_fixture(&checkout);
    let (p, w) = planning_project(&r.hub, &r.cookie, &checkout, "linux");
    let map = register_synthetic_map(&r.hub, &r.cookie, &p, &w, "linux");
    let expected = map_preview(&r.hub, &r.cookie, &map, 1);
    let body = serde_json::json!({"request_id":"lost-map-reply","expected":expected}).to_string();
    let (status, v) = post(&r.hub, &r.cookie, "/api/source-launches", &body);
    assert_eq!(status, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_owned();
    wait_until("map's first tab operation", || {
        count(&r.spoke_log, "tab create") == 1
    });
    assert!(
        std::fs::read_to_string(checkout.join("issues/01-ticket.md"))
            .unwrap()
            .contains("Drover claim: lost-map-reply")
    );
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_until("uncertain map launch", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "unknown"
    });
    let (_, retry) = post(&r.hub, &r.cookie, "/api/source-launches", &body);
    assert_eq!(retry["run"]["id"], id);
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();
    r.hub = start_remote_hub(
        &r._dir.path().join("hub"),
        &r.spoke,
        &[
            ("FAKE_SSH_DOWN", r.down.to_str().unwrap()),
            ("FAKE_SSH_PIDFILE", r.pids.to_str().unwrap()),
        ],
    );
    r.cookie = login(&r.hub);
    let (_, retry) = post(&r.hub, &r.cookie, "/api/source-launches", &body);
    assert_eq!(retry["run"]["id"], id);
    assert_eq!(retry["run"]["status"], "unknown");
    std::thread::sleep(Duration::from_millis(3500));
    std::fs::remove_file(&r.down).unwrap();
    wait_host(&r.hub, &r.cookie, "map host reconnect", |v| {
        v["state"] == "connected"
    });
    assert!(
        std::fs::read_to_string(checkout.join("issues/01-ticket.md"))
            .unwrap()
            .contains("Status: claimed")
    );
    assert!(
        std::fs::read_to_string(checkout.join("issues/04-ticket.md"))
            .unwrap()
            .contains("Status: claimed")
    );
    wait_until("completed remote launch reconciliation", || {
        run_view(&r.hub, &r.cookie, &id)["detail"]
            .as_str()
            .unwrap()
            .contains("recorded start and current conversation continuity")
    });
    assert_call_counts_stay(
        &r.spoke_log,
        &[("tab create", 1), ("agent start", 0), ("agent prompt", 0)],
    );
    assert_eq!(count(&r.spoke_log, "tab create"), 1);
    assert_eq!(count(&r.spoke_log, "agent start"), 0);
    assert_eq!(count(&r.spoke_log, "agent prompt"), 0);
}

#[test]
fn a_claim_refused_after_preview_never_starts_an_asynchronous_tab() {
    let dir = tempfile::tempdir().unwrap();
    let checkout = dir.path().join("checkout");
    planning_fixture(&checkout);
    let log = dir.path().join("calls");
    let spoke = start_spoke(
        &dir.path().join("spoke"),
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let held = dir.path().join("claim-held");
    let h = start_remote_hub(
        &dir.path().join("hub"),
        &spoke,
        &[("FAKE_SSH_CLAIM_HOLD", held.to_str().unwrap())],
    );
    let c = login(&h);
    wait_host(&h, &c, "claim host", |v| v["state"] == "connected");
    let (p, w) = planning_project(&h, &c, &checkout, "linux");
    let map = register_synthetic_map(&h, &c, &p, &w, "linux");
    let expected = map_preview(&h, &c, &map, 1);
    std::fs::write(&held, "hold before spoke claim").unwrap();
    std::thread::scope(|scope| {
        let posting = scope.spawn(|| {
            post(
                &h,
                &c,
                "/api/source-launches",
                &serde_json::json!({"request_id":"late-refusal","expected":expected}).to_string(),
            )
        });
        wait_until("claim reaches spoke boundary", || {
            held.with_extension("observed").exists()
                || std::path::PathBuf::from(format!("{}.observed", held.display())).exists()
        });
        let claimed = Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["tracker", "claim", "--checkout"])
            .arg(&checkout)
            .args([
                "--map",
                "map.md",
                "--ticket",
                "1",
                "--token",
                "external-claim",
            ])
            .output()
            .unwrap();
        assert!(
            claimed.status.success(),
            "{}",
            String::from_utf8_lossy(&claimed.stderr)
        );
        std::fs::remove_file(&held).unwrap();
        let (status, reply) = posting.join().unwrap();
        assert_eq!(status, 200, "{reply}");
        assert_eq!(reply["run"]["status"], "failed", "{reply}");
        assert_call_counts_stay(&log, &[("tab create", 0), ("agent start", 0)]);
    });
}

#[test]
fn local_tracker_cli_and_hub_dispatch_use_the_same_atomic_claim() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let log = state.path().join("calls");
    let h = start_with(
        state.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let expected = map_preview(&h, &c, &map, 1);
    let body = serde_json::json!({"request_id":"web-claim","expected":expected}).to_string();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let b = barrier.clone();
    let checkout = root.path().to_path_buf();
    let cli = std::thread::spawn(move || {
        b.wait();
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["tracker", "claim", "--checkout"])
            .arg(checkout)
            .args([
                "--map",
                "map.md",
                "--ticket",
                "1",
                "--token",
                "external-claim",
            ])
            .output()
            .unwrap()
            .status
            .success()
    });
    let b = barrier.clone();
    let port = h.port;
    let cookie = c.clone();
    let web = std::thread::spawn(move || {
        b.wait();
        req(
            port,
            "POST",
            "/api/source-launches",
            &format!("127.0.0.1:{port}"),
            Some(&cookie),
            Some(&body),
        )
        .0
    });
    barrier.wait();
    let cli_won = cli.join().unwrap();
    let status = web.join().unwrap();
    let text = std::fs::read_to_string(root.path().join("issues/01-ticket.md")).unwrap();
    if cli_won {
        assert!(text.contains("Drover claim: external-claim"));
        assert_call_counts_stay(&log, &[("tab create", 0)]);
        assert_eq!(count(&log, "tab create"), 0);
    } else {
        assert!(text.contains("Drover claim: web-claim"));
        assert_eq!(status, 200);
        wait_until("web claim launch", || count(&log, "tab create") == 1);
    }
    assert!(text.contains("Status: claimed"));
}

#[test]
fn committed_claim_without_launch_recovers_after_lost_reply_or_failed_hub_save() {
    for lose_reply in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let spoke = start_spoke(
            &dir.path().join("spoke"),
            &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
        );
        let hub_dir = dir.path().join("hub");
        let trigger = dir.path().join("claim-fault");
        let down = dir.path().join("down");
        let release_hold = dir.path().join("release-reply-hold");
        let env = [
            ("FAKE_SSH_CLAIM_FAULT", trigger.to_str().unwrap()),
            ("FAKE_SSH_DOWN", down.to_str().unwrap()),
            ("FAKE_SSH_RELEASE_HOLD", release_hold.to_str().unwrap()),
        ];
        let mut h = start_remote_hub(&hub_dir, &spoke, &env);
        let mut c = login(&h);
        wait_host(&h, &c, "connected for source", |v| {
            v["state"] == "connected"
        });
        let root = dir.path().join("checkout");
        planning_fixture(&root);
        let (p, w) = planning_project(&h, &c, &root, "linux");
        let map = register_synthetic_map(&h, &c, &p, &w, "linux");
        let expected = map_preview(&h, &c, &map, 1);
        let tmp = hub_dir.join("state").join("state.json.tmp");
        std::fs::write(
            &trigger,
            if lose_reply {
                "drop".to_owned()
            } else {
                tmp.to_str().unwrap().to_owned()
            },
        )
        .unwrap();
        let body = serde_json::json!({"request_id":"claim-fault", "expected":expected}).to_string();
        let _ = post(&h, &c, "/api/source-launches", &body);
        assert!(
            trigger.with_extension("observed").exists()
                || std::path::PathBuf::from(format!("{}.observed", trigger.display())).exists()
        );
        assert!(std::fs::read_to_string(root.join("issues/01-ticket.md"))
            .unwrap()
            .contains("Drover claim: claim-fault"));
        assert_eq!(count(&log, "tab create"), 0);
        if lose_reply {
            wait_until("one compensation diagnostic", || {
                run_view(
                    &h,
                    &c,
                    get(&h, &c, "/api/run-summaries/v1")["runs"][0]["id"]
                        .as_str()
                        .unwrap(),
                )["detail"]
                    .as_str()
                    .unwrap()
                    .contains("release could not be confirmed")
            });
            let before = get(&h, &c, "/api/run-summaries/v1")["runs"][0]["detail"].clone();
            std::thread::sleep(Duration::from_millis(5500));
            assert_eq!(
                get(&h, &c, "/api/run-summaries/v1")["runs"][0]["detail"],
                before
            );
        }
        h.child.kill().unwrap();
        h.child.wait().unwrap();
        if tmp.is_dir() {
            std::fs::remove_dir(&tmp).unwrap();
        }
        if down.exists() {
            std::fs::remove_file(&down).unwrap();
        }
        std::fs::write(&release_hold, "hold only the restart compensation reply").unwrap();
        h = start_remote_hub(&hub_dir, &spoke, &env);
        c = login(&h);
        wait_until("prelaunch claim compensated after restart", || {
            std::fs::read_to_string(root.join("issues/01-ticket.md"))
                .unwrap()
                .contains("Status: open")
        });
        wait_until("successful compensation reply held", || {
            std::path::PathBuf::from(format!("{}.observed", release_hold.display())).exists()
        });
        // The source is already open, while the RPC acknowledgment (and hub
        // phase commit) is intentionally held. File state alone is not readiness.
        assert_eq!(
            get(&h, &c, "/api/run-summaries/v1")["runs"][0]["source_stage"],
            "preparing"
        );
        eprintln!("controlled recovery boundary: source_open=true release_reply_held=true hub_preparing=true");
        std::fs::remove_file(&release_hold).unwrap();
        wait_until("source and hub compensation both committed", || {
            std::fs::read_to_string(root.join("issues/01-ticket.md"))
                .unwrap()
                .contains("Status: open")
                && get(&h, &c, "/api/run-summaries/v1")["runs"][0]["source_stage"] == "released"
        });
        let (status, replay) = post(&h, &c, "/api/source-launches", &body);
        assert_eq!(status, 200, "{replay}");
        assert_eq!(replay["run"]["status"], "failed");
        assert_eq!(replay["run"]["source_stage"], "released");
        assert_eq!(count(&log, "tab create"), 0);
        assert_eq!(count(&log, "agent start"), 0);
        assert!(std::fs::read_to_string(root.join("issues/04-ticket.md"))
            .unwrap()
            .contains("Status: claimed"));
    }
}
fn map_lifecycle(
    h: &Hub,
    cookie: &str,
    map: &str,
    action: &str,
    revision: Option<u64>,
) -> (u16, serde_json::Value) {
    let revision = revision.unwrap_or_else(|| {
        let (status, preview) = post(
            h,
            cookie,
            &format!("/api/maps/{map}/lifecycle/preview"),
            &serde_json::json!({"action":action}).to_string(),
        );
        assert_eq!(status, 200, "{preview}");
        preview["lifecycle_preview"]["registration_revision"]
            .as_u64()
            .unwrap()
    });
    post(
        h,
        cookie,
        &format!("/api/maps/{map}/lifecycle"),
        &serde_json::json!({"action":action,"registration_revision":revision}).to_string(),
    )
}
fn planning_maps(h: &Hub, cookie: &str) -> serde_json::Value {
    get(h, cookie, "/api/planning")["planning"].clone()
}

#[test]
fn map_archive_restore_and_detach_are_state_only_and_bound_to_the_preview() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let files: Vec<_> = ["map.md", "issues/01-ticket.md", "issues/04-ticket.md"]
        .iter()
        .map(|f| (f, std::fs::read(root.path().join(f)).unwrap()))
        .collect();
    let (status, preview) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/lifecycle/preview"),
        r#"{"action":"archive"}"#,
    );
    assert_eq!(status, 200, "{preview}");
    let preview = &preview["lifecycle_preview"];
    assert_eq!(preview["runs"], 0);
    assert_eq!(preview["attachments"], 0);
    assert_eq!(preview["claims"], 0);
    assert!(preview["source_path"].as_str().unwrap().ends_with("map.md"));
    assert!(preview["notice"]
        .as_str()
        .unwrap()
        .contains("source file is not touched"));
    // A confirmation bound to another registration revision refuses.
    let (status, stale) = map_lifecycle(&h, &c, &map, "archive", Some(99));
    assert_eq!(status, 400, "{stale}");
    assert!(stale["error"].as_str().unwrap().contains("preview again"));
    assert!(planning_maps(&h, &c)["maps"][0]["archive"].is_null());
    let (status, v) = map_lifecycle(&h, &c, &map, "archive", None);
    assert_eq!(status, 200, "{v}");
    assert!(v["map"]["archive"]["at_ms"].is_u64());
    // Frozen: no refresh, dispatch preview or duplicate registration.
    assert_eq!(
        post(&h, &c, &format!("/api/maps/{map}/refresh"), "{}").0,
        400
    );
    assert_eq!(
        post(
            &h,
            &c,
            "/api/source-launches/preview",
            &serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":2},"options":{}})
                .to_string()
        )
        .0,
        400
    );
    let (status, duplicate) = post(
        &h,
        &c,
        &format!("/api/projects/{p}/maps"),
        &serde_json::json!({"host":"local","path":"map.md","workstream_id":w}).to_string(),
    );
    assert_eq!(status, 400, "{duplicate}");
    assert!(duplicate["error"].as_str().unwrap().contains("Restore"));
    let (status, v) = map_lifecycle(&h, &c, &map, "restore", None);
    assert_eq!(status, 200, "{v}");
    assert!(v["map"]["archive"].is_null());
    assert!(v["map"]["unavailable"].is_null(), "{v}");
    assert_eq!(
        post(&h, &c, &format!("/api/maps/{map}/refresh"), "{}").0,
        200
    );
    // Detach with the source gone: nothing reads it.
    let moved = root.path().with_extension("away");
    std::fs::rename(root.path(), &moved).unwrap();
    let (status, v) = map_lifecycle(&h, &c, &map, "detach", None);
    assert_eq!(status, 200, "{v}");
    std::fs::rename(&moved, root.path()).unwrap();
    for (file, bytes) in &files {
        assert_eq!(&std::fs::read(root.path().join(file)).unwrap(), bytes);
    }
    let planning = planning_maps(&h, &c);
    assert!(planning["maps"].as_array().unwrap().is_empty());
    assert_eq!(planning["detached"][&map]["title"], "Synthetic map");
    assert_eq!(map_lifecycle(&h, &c, &map, "detach", Some(1)).0, 400);
    // Re-registering the same source is a fresh registration with a new ID.
    let fresh = register_synthetic_map(&h, &c, &p, &w, "local");
    assert_ne!(fresh, map);
    let planning = planning_maps(&h, &c);
    assert_eq!(planning["maps"][0]["registration_revision"], 1);
    assert!(planning["maps"][0]["retired_numbers"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn a_live_linked_run_blocks_map_archive_and_detach() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let panes = state.path().join("panes.json");
    write_pane_snapshot(&panes,r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"source-session","agent_status":"idle"}]}"#).unwrap();
    let h = start_with(
        state.path(),
        "demo",
        &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
    );
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let expected = map_preview(&h, &c, &map, 1);
    let body = serde_json::json!({"request_id":"lifecycle-live","expected":expected}).to_string();
    let (status, v) = post(&h, &c, "/api/source-launches", &body);
    assert_eq!(status, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_owned();
    wait_until("source launch", || {
        run_view(&h, &c, &id)["status"] == "running"
    });
    for action in ["archive", "detach"] {
        let (status, preview) = post(
            &h,
            &c,
            &format!("/api/maps/{map}/lifecycle/preview"),
            &serde_json::json!({"action":action}).to_string(),
        );
        assert_eq!(status, 200, "{preview}");
        let preview = &preview["lifecycle_preview"];
        assert_eq!(preview["runs"], 1);
        assert_eq!(preview["claims"], 1);
        assert_eq!(preview["blockers"][0]["run_id"], id);
        let (status, refused) = map_lifecycle(&h, &c, &map, action, None);
        assert_eq!(status, 400, "{refused}");
        assert!(refused["error"].as_str().unwrap().contains("blocked"));
    }
    let planning = planning_maps(&h, &c);
    assert!(planning["maps"][0]["archive"].is_null());
    assert!(
        std::fs::read_to_string(root.path().join("issues/01-ticket.md"))
            .unwrap()
            .contains("Drover claim: lifecycle-live")
    );
}

#[test]
fn map_read_timeout_does_not_start_another_blocking_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("checkout");
    planning_fixture(&root);
    let map_path = root.join("map.md").canonicalize().unwrap();
    let armed = map_path.with_extension("md.armed");
    let entered = map_path.with_extension("md.entered");
    let shim = filesystem_fault_shim(dir.path());
    let h = start_with(
        &dir.path().join("hub"),
        "demo",
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_HOLD_MAP_READ", map_path.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (project, ws) = planning_project(&h, &cookie, &root, "local");
    let map = register_synthetic_map(&h, &cookie, &project, &ws, "local");
    let route = format!("/api/maps/{map}/refresh");
    std::fs::write(&armed, "").unwrap();
    let (status, first) = post(&h, &cookie, &route, "{}");
    assert_eq!(status, 200, "{first}");
    assert!(
        first["map"]["unavailable"]
            .as_str()
            .unwrap()
            .contains("timed out"),
        "{first}"
    );
    let (status, second) = post(&h, &cookie, &route, "{}");
    std::fs::remove_file(armed).unwrap();
    assert_eq!(status, 400, "{second}");
    assert!(
        second["error"]
            .as_str()
            .unwrap()
            .contains("map read is still in progress"),
        "{second}"
    );
    assert_eq!(std::fs::read_to_string(entered).unwrap(), "read\n");
}

#[test]
fn one_authoritative_map_cannot_be_registered_in_two_projects_or_via_alias() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    std::os::unix::fs::symlink(root.path().join("map.md"), root.path().join("alias.md")).unwrap();
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let (other, ow) = planning_project(&h, &c, root.path(), "local");
    for path in ["map.md", "alias.md"] {
        let (status, v) = post(
            &h,
            &c,
            &format!("/api/projects/{other}/maps"),
            &serde_json::json!({"host":"local","path":path,"workstream_id":ow}).to_string(),
        );
        assert_eq!(status, 400, "{v}");
    }
    let (status, v) = post(
        &h,
        &c,
        &format!("/api/projects/{p}/maps"),
        &serde_json::json!({"map_id":map,"host":"local","path":"alias.md","workstream_id":w})
            .to_string(),
    );
    assert_eq!(status, 200, "{v}");
}

#[test]
fn delayed_cross_process_claim_cannot_reverse_completed_release_cancellation() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let snapshot = drover::planning::execute_sync(drover::planning::SourceOperation::ReadMap {
        checkout: root.path().to_str().unwrap().into(),
        path: "map.md".into(),
    })
    .unwrap()
    .snapshot
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    runtime.spawn_blocking(move || {
        started_tx.send(()).unwrap();
        resume_rx.recv().unwrap();
    });
    started_rx.recv().unwrap();
    let source = drover::host::Herdr::Local(drover::herdr::HerdrClient::new("unused", "demo"));
    let timed_out = runtime
        .block_on(source.source_operation(
            drover::host::RequestIdentity {
                target: None,
                id: "delayed",
                spoke: None,
                session: "demo",
            },
            drover::planning::SourceOperation::Claim {
                checkout: root.path().to_str().unwrap().into(),
                path: "map.md".into(),
                ticket: 1,
                revision: snapshot.revision,
                token: "cancelled-worker".into(),
            },
        ))
        .unwrap_err();
    assert_eq!(timed_out.kind, "timeout");
    // The timeout drops the JoinHandle while its Claim remains queued. A different
    // process completes compensation before that blocking worker can execute.
    let release = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args([
            "tracker",
            "release",
            "--checkout",
            root.path().to_str().unwrap(),
            "--map",
            "map.md",
            "--ticket",
            "1",
            "--token",
            "cancelled-worker",
        ])
        .output()
        .unwrap();
    assert!(
        release.status.success(),
        "{}",
        String::from_utf8_lossy(&release.stderr)
    );
    resume_tx.send(()).unwrap();
    runtime.shutdown_timeout(Duration::from_secs(3));
    let replay = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args([
            "tracker",
            "claim",
            "--checkout",
            root.path().to_str().unwrap(),
            "--map",
            "map.md",
            "--ticket",
            "1",
            "--token",
            "cancelled-worker",
        ])
        .output()
        .unwrap();
    assert!(!replay.status.success());
    assert!(String::from_utf8_lossy(&replay.stderr).contains("cancelled"));
    assert!(
        std::fs::read_to_string(root.path().join("issues/01-ticket.md"))
            .unwrap()
            .contains("Status: open")
    );
    assert!(
        std::fs::read_to_string(root.path().join("issues/04-ticket.md"))
            .unwrap()
            .contains("Status: claimed")
    );
}

#[test]
fn project_map_and_owner_decisions_work_without_a_destination_workstream() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (_, p) = post(&h, &c, "/api/projects", r#"{"name":"No destination yet"}"#);
    let p = p["project"]["id"].as_str().unwrap();
    post(
        &h,
        &c,
        &format!("/api/projects/{p}/execution"),
        &serde_json::json!({"default_host":"local","checkouts":{"local":root.path()}}).to_string(),
    );
    let (status, v) = post(
        &h,
        &c,
        &format!("/api/projects/{p}/maps"),
        r#"{"host":"local","path":"map.md"}"#,
    );
    assert_eq!(status, 200, "{v}");
    assert!(v["map"]["default_workstream_id"].is_null());
    let map = v["map"]["id"].as_str().unwrap();
    let (ok, refusal) = wayfinder_command(state.path(), map, 1, "no-default-command");
    assert!(!ok, "{refusal}");
    assert!(
        refusal.to_string().contains("destination workstream"),
        "{refusal}"
    );
    assert_eq!(
        get(&h, &c, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(
        std::fs::read_to_string(root.path().join("issues/01-ticket.md"))
            .unwrap()
            .contains("Status: open")
    );
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/preview",
        &serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":1},"options":{}})
            .to_string(),
    );
    assert_eq!(status, 400, "{v}");
    let revision =
        get(&h, &c, "/api/planning")["planning"]["maps"][0]["snapshot"]["revision"].clone();
    let authority = decision_authority(&get(&h, &c, "/api/planning")["planning"]["maps"][0]);
    let body = serde_json::json!({"authority":authority,"revision":revision,"request_id":"no-destination","answer":"Use green"});
    prepare_decision(&h, &c, &format!("/api/maps/{map}/decisions/5"), &body);
    let (status, v) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &body.to_string(),
    );
    assert_eq!(status, 200, "{v}");
    let (_, w) = post(
        &h,
        &c,
        &format!("/api/projects/{p}/workstreams"),
        r#"{"name":"Later destination"}"#,
    );
    let (status,v)=post(&h,&c,"/api/source-launches/preview",&serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":1},"options":{"workstream_id":w["workstream"]["id"]}}).to_string());
    assert_eq!(status, 200, "{v}");
}
#[test]
fn local_source_confirmations_and_replays_are_bound_to_actual_herdr_selector() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let document = root.path().join("README");
    std::fs::write(&document, "Document prose").unwrap();
    let state = tempfile::tempdir().unwrap();
    let mut h = start(state.path(), "original");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let map_expected = map_preview(&h, &c, &map, 1);
    post(&h,&c,"/api/artifacts/attach",&serde_json::json!({"scope":{"kind":"workstream","id":w},"reference":{"kind":"file","host":"local","path":document},"group":"doc","title":"Readme"}).to_string());
    let attachment = get(&h, &c, "/api/artifacts")["artifact_data"]["attachments"][0]["id"].clone();
    let (_, v) = post(
        &h,
        &c,
        "/api/source-launches/preview",
        &serde_json::json!({"request":{"kind":"document","attachment_id":attachment},"options":{}})
            .to_string(),
    );
    let doc_expected = v["source_preview"].clone();
    assert_eq!(map_expected["execution_session"], "original");
    assert_eq!(doc_expected["execution_session"], "original");
    let body =
        serde_json::json!({"request_id":"existing-document","expected":doc_expected}).to_string();
    let (status, v) = post(&h, &c, "/api/source-launches", &body);
    assert_eq!(status, 200, "{v}");
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    h = start(state.path(), "replacement");
    let c = login(&h);
    for (id, expected) in [("old-map", map_expected), ("old-doc", doc_expected.clone())] {
        let (status, v) = post(
            &h,
            &c,
            "/api/source-launches",
            &serde_json::json!({"request_id":id,"expected":expected}).to_string(),
        );
        assert_eq!(status, 400, "{v}");
    }
    assert!(
        std::fs::read_to_string(root.path().join("issues/01-ticket.md"))
            .unwrap()
            .contains("Status: open")
    );
    assert_eq!(
        get(&h, &c, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (status, replay) = post(&h, &c, "/api/source-launches", &body);
    assert_eq!(status, 200, "{replay}");
    assert_eq!(replay["run"]["herdr_session"], "original");
    assert_eq!(
        get(&h, &c, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

fn prepare_decision(h: &Hub, cookie: &str, endpoint: &str, body: &serde_json::Value) {
    let (status, value) = post(h, cookie, &format!("{endpoint}/prepare"), &body.to_string());
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["decision"]["outcome"]["kind"], "not_sent", "{value}");
}
fn decision_authority(map: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({"registration":map["source"],"registration_revision":map["registration_revision"],"checkout":map["snapshot"]["checkout"],"location":map["snapshot"]["location"]})
}
#[test]
fn map_decision_recovery_reads_never_admit_unknown_or_replay_confirmed_source_writes() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let cookie = login(&h);
    let (project, workstream) = planning_project(&h, &cookie, root.path(), "local");
    let map = register_synthetic_map(&h, &cookie, &project, &workstream, "local");
    let tracked = get(&h, &cookie, "/api/planning")["planning"]["maps"][0].clone();
    let endpoint = format!("/api/maps/{map}/decisions/5");
    let body = serde_json::json!({"authority":decision_authority(&tracked),"revision":tracked["snapshot"]["revision"],"request_id":"read-only-recovery","answer":"Original synthetic recovery choice"});
    let ticket = root.path().join("issues/05-ticket.md");
    let source = root.path().join("map.md");
    let original = (
        std::fs::read(&ticket).unwrap(),
        std::fs::read(&source).unwrap(),
    );
    let status_path = format!("{endpoint}/requests/read-only-recovery");
    let unknown = get(&h, &cookie, &status_path);
    assert_eq!(unknown["decision"]["outcome"]["kind"], "uncertain");
    assert_eq!(unknown["decision"]["retry_allowed"], false);
    // Even an explicit old client POST has no proof that this legacy request was not sent.
    let (_, unknown) = post(&h, &cookie, &endpoint, &body.to_string());
    assert_eq!(unknown["outcome"]["kind"], "uncertain");
    assert_eq!(
        (
            std::fs::read(&ticket).unwrap(),
            std::fs::read(&source).unwrap()
        ),
        original
    );
    prepare_decision(&h, &cookie, &endpoint, &body);
    for _ in 0..2 {
        let never_sent = get(&h, &cookie, &status_path);
        assert_eq!(never_sent["decision"]["outcome"]["kind"], "not_sent");
        assert_eq!(never_sent["decision"]["retry_allowed"], true);
        assert_eq!(
            (
                std::fs::read(&ticket).unwrap(),
                std::fs::read(&source).unwrap()
            ),
            original
        );
    }
    let (_, committed) = post(&h, &cookie, &endpoint, &body.to_string());
    assert_eq!(committed["outcome"]["kind"], "committed", "{committed}");
    let written = (
        std::fs::read(&ticket).unwrap(),
        std::fs::read(&source).unwrap(),
    );
    let confirmed = get(&h, &cookie, &status_path);
    assert_eq!(confirmed["decision"]["outcome"]["kind"], "confirmed");
    assert_eq!(confirmed["decision"]["retry_allowed"], false);
    let (_, repeated) = post(&h, &cookie, &endpoint, &body.to_string());
    assert_eq!(repeated["outcome"]["kind"], "committed");
    assert_eq!(
        (
            std::fs::read(&ticket).unwrap(),
            std::fs::read(&source).unwrap()
        ),
        written
    );
    let record =
        get(&h, &cookie, "/api/planning")["planning"]["decisions"]["read-only-recovery"].clone();
    assert!(!record
        .to_string()
        .contains("Original synthetic recovery choice"));
    let mut changed = body;
    changed["answer"] = "Another intent cannot reuse the receipt".into();
    let (_, rejected) = post(&h, &cookie, &endpoint, &changed.to_string());
    assert_eq!(rejected["outcome"]["kind"], "uncertain");
    assert_eq!(
        (
            std::fs::read(&ticket).unwrap(),
            std::fs::read(&source).unwrap()
        ),
        written
    );
}

#[test]
fn decision_refusal_is_structured_and_cancels_delayed_writes_on_local_and_spoke_sources() {
    for remote_host in [false, true] {
        let r = remote(&[]);
        wait_host(&r.hub, &r.cookie, "decision source connected", |v| {
            v["state"] == "connected"
        });
        let root = r._dir.path().join("decision-fixture");
        planning_fixture(&root);
        let host = if remote_host { "linux" } else { "local" };
        let (p, w) = planning_project(&r.hub, &r.cookie, &root, host);
        let map = register_synthetic_map(&r.hub, &r.cookie, &p, &w, host);
        let tracked = get(&r.hub, &r.cookie, "/api/planning")["planning"]["maps"][0].clone();
        let body = serde_json::json!({"authority":decision_authority(&tracked),"revision":tracked["snapshot"]["revision"],"request_id":"stale-decision","answer":"Use green"});
        prepare_decision(
            &r.hub,
            &r.cookie,
            &format!("/api/maps/{map}/decisions/5"),
            &body,
        );
        let other = root.join("issues/02-ticket.md");
        let original = std::fs::read(&other).unwrap();
        std::fs::write(
            &other,
            "# Changed unrelated ticket\nType: task\nStatus: open\n",
        )
        .unwrap();
        let endpoint = format!("/api/maps/{map}/decisions/5");
        let (status, v) = post(&r.hub, &r.cookie, &endpoint, &body.to_string());
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["outcome"]["kind"], "refused", "{v}");
        // Even restoring identical source bytes cannot let a delayed old request write.
        std::fs::write(&other, original).unwrap();
        let (_, v) = post(&r.hub, &r.cookie, &endpoint, &body.to_string());
        assert_eq!(v["outcome"]["kind"], "refused", "{v}");
        assert!(!std::fs::read_to_string(root.join("issues/05-ticket.md"))
            .unwrap()
            .contains("## Answer"));
        let mut fresh = body;
        fresh["request_id"] = "reviewed-again".into();
        prepare_decision(&r.hub, &r.cookie, &endpoint, &fresh);
        let (_, v) = post(&r.hub, &r.cookie, &endpoint, &fresh.to_string());
        assert_eq!(v["outcome"]["kind"], "committed", "{v}");
    }
}
#[test]
fn saved_decisions_cannot_follow_host_alias_or_registration_changes() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "authority source connected", |v| {
        v["state"] == "connected"
    });
    let root = r._dir.path().join("authority-fixture");
    planning_fixture(&root);
    std::os::unix::fs::symlink(root.join("map.md"), root.join("alias.md")).unwrap();
    let (p, w) = planning_project(&r.hub, &r.cookie, &root, "local");
    post(
        &r.hub,
        &r.cookie,
        &format!("/api/projects/{p}/execution"),
        &serde_json::json!({"default_host":"local","checkouts":{"local":root,"linux":root}})
            .to_string(),
    );
    let map = register_synthetic_map(&r.hub, &r.cookie, &p, &w, "local");
    let tracked = get(&r.hub, &r.cookie, "/api/planning")["planning"]["maps"][0].clone();
    let mut body = serde_json::json!({"authority":decision_authority(&tracked),"revision":tracked["snapshot"]["revision"],"request_id":"original-authority","answer":"Stay on original host"});
    let endpoint = format!("/api/maps/{map}/decisions/5");
    prepare_decision(&r.hub, &r.cookie, &endpoint, &body);
    for (host, path) in [
        ("linux", "map.md"),
        ("linux", "alias.md"),
        ("local", "map.md"),
    ] {
        let (_, v) = post(
            &r.hub,
            &r.cookie,
            &format!("/api/projects/{p}/maps"),
            &serde_json::json!({"map_id":map,"host":host,"path":path,"workstream_id":w})
                .to_string(),
        );
        assert_eq!(
            v["map"]["snapshot"]["revision"], tracked["snapshot"]["revision"],
            "fixture paths/content should stay identical after canonicalization"
        );
        let (status, v) = post(&r.hub, &r.cookie, &endpoint, &body.to_string());
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["outcome"]["kind"], "uncertain", "{v}");
        assert!(!std::fs::read_to_string(root.join("issues/05-ticket.md"))
            .unwrap()
            .contains("## Answer"));
    }
    let latest = get(&r.hub, &r.cookie, "/api/planning")["planning"]["maps"][0].clone();
    body["authority"] = decision_authority(&latest);
    body["authority"]["registration"]["spoke_id"] = "replacement-spoke".into();
    let (_, v) = post(&r.hub, &r.cookie, &endpoint, &body.to_string());
    assert_eq!(v["outcome"]["kind"], "uncertain");
    assert!(!std::fs::read_to_string(root.join("issues/05-ticket.md"))
        .unwrap()
        .contains("## Answer"));
}
#[test]
fn timed_out_decision_worker_cannot_write_after_confirmed_no_write_refusal() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    use drover::planning::{execute_sync, DecisionRefused, SourceOperation};
    let checkout = root.path().to_str().unwrap().to_owned();
    let snapshot = execute_sync(SourceOperation::ReadMap {
        checkout: checkout.clone(),
        path: "map.md".into(),
    })
    .unwrap()
    .snapshot
    .unwrap();
    let operation = SourceOperation::Resolve {
        location: snapshot.location.clone(),
        checkout: checkout.clone(),
        path: "map.md".into(),
        ticket: 5,
        revision: snapshot.revision,
        request_id: "late-decision".into(),
        answer: "Delayed answer".into(),
        held_claim: None,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    runtime.spawn_blocking(move || {
        started_tx.send(()).unwrap();
        resume_rx.recv().unwrap();
    });
    started_rx.recv().unwrap();
    let source = drover::host::Herdr::Local(drover::herdr::HerdrClient::new("unused", "demo"));
    let error = runtime
        .block_on(source.source_operation(
            drover::host::RequestIdentity {
                target: None,
                id: "decision",
                spoke: None,
                session: "demo",
            },
            operation.clone(),
        ))
        .unwrap_err();
    assert_eq!(error.kind, "timeout");
    let other = root.path().join("issues/02-ticket.md");
    let original = std::fs::read(&other).unwrap();
    std::fs::write(&other, "# Other edit\nType: task\nStatus: open\n").unwrap();
    assert!(execute_sync(operation.clone())
        .unwrap_err()
        .is::<DecisionRefused>());
    std::fs::write(&other, original).unwrap();
    resume_tx.send(()).unwrap();
    runtime.shutdown_timeout(Duration::from_secs(3));
    assert!(execute_sync(operation).unwrap_err().is::<DecisionRefused>());
    assert!(
        !std::fs::read_to_string(root.path().join("issues/05-ticket.md"))
            .unwrap()
            .contains("## Answer")
    );
}

#[test]
fn destination_edits_and_canonical_aliases_preserve_partial_decision_authority() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipping chmod-based partial-write injection: root bypasses directory permissions; run as an unprivileged user");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    std::os::unix::fs::symlink(root.path().join("map.md"), root.path().join("alias.md")).unwrap();
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let (_, other) = post(
        &h,
        &c,
        &format!("/api/projects/{p}/workstreams"),
        r#"{"name":"Another destination"}"#,
    );
    let other = other["workstream"]["id"].as_str().unwrap();
    let tracked = get(&h, &c, "/api/planning")["planning"]["maps"][0].clone();
    let body = serde_json::json!({"authority":decision_authority(&tracked),"revision":tracked["snapshot"]["revision"],"request_id":"destination-stable","answer":"Original answer survives destination edits"});
    prepare_decision(&h, &c, &format!("/api/maps/{map}/decisions/5"), &body);
    std::fs::write(root.path().join("map.md.drover-lock"), "").unwrap();
    let readonly = ReadOnlyDirectory::new(root.path());
    let (_, partial) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &body.to_string(),
    );
    drop(readonly);
    assert_eq!(partial["outcome"]["kind"], "uncertain", "{partial}");
    assert!(
        std::fs::read_to_string(root.path().join("issues/05-ticket.md"))
            .unwrap()
            .contains("Status: resolved")
    );
    assert!(!std::fs::read_to_string(root.path().join("map.md"))
        .unwrap()
        .contains("Original answer"));
    let frozen_dispatch = map_preview(&h, &c, &map, 1);
    for (destination, path) in [
        (Some(other), "map.md"),
        (None, "map.md"),
        (Some(w.as_str()), "alias.md"),
    ] {
        let (status,v)=post(&h,&c,&format!("/api/projects/{p}/maps"),&serde_json::json!({"map_id":map,"host":"local","path":path,"workstream_id":destination}).to_string());
        assert_eq!(status, 200, "{v}");
        assert_eq!(
            v["map"]["registration_revision"],
            tracked["registration_revision"]
        );
        if destination == Some(other) {
            let (status,v)=post(&h,&c,"/api/source-launches",&serde_json::json!({"request_id":"stale-default-dispatch","expected":frozen_dispatch}).to_string());
            assert_eq!(status, 400, "{v}");
        }
    }
    let before = (
        std::fs::read(root.path().join("map.md")).unwrap(),
        std::fs::read(root.path().join("issues/05-ticket.md")).unwrap(),
    );
    let status = get(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5/requests/destination-stable"),
    );
    assert_eq!(
        status["decision"]["outcome"]["kind"], "uncertain",
        "{status}"
    );
    assert_eq!(status["decision"]["retry_allowed"], false);
    assert_eq!(
        (
            std::fs::read(root.path().join("map.md")).unwrap(),
            std::fs::read(root.path().join("issues/05-ticket.md")).unwrap()
        ),
        before
    );
    let (_, complete) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &body.to_string(),
    );
    assert_eq!(complete["outcome"]["kind"], "uncertain", "{complete}");
    let (_, replay) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &body.to_string(),
    );
    assert_eq!(replay["outcome"]["kind"], "uncertain");
    assert_eq!(
        std::fs::read_to_string(root.path().join("issues/05-ticket.md"))
            .unwrap()
            .matches("Original answer survives")
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("map.md"))
            .unwrap()
            .matches("Original answer survives")
            .count(),
        0
    );
    assert!(get(&h, &c, "/api/run-summaries/v1")["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    // A destination-only edit during an outage must not remove the old canonical pin.
    std::fs::rename(
        root.path().join("map.md"),
        root.path().join("temporarily-offline.md"),
    )
    .unwrap();
    let (_, offline) = post(
        &h,
        &c,
        &format!("/api/projects/{p}/maps"),
        &serde_json::json!({"map_id":map,"host":"local","path":"alias.md","workstream_id":null})
            .to_string(),
    );
    assert!(offline["map"]["unavailable"].is_string());
    assert_eq!(
        offline["map"]["location_binding"],
        tracked["location_binding"]
    );
    let replacement = root.path().join("replacement-boundary");
    std::fs::create_dir_all(replacement.join("issues")).unwrap();
    std::fs::write(replacement.join("map.md"), "# Different source\n").unwrap();
    fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let destination = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                std::fs::create_dir(&destination).unwrap();
                copy_tree(&entry.path(), &destination);
            } else {
                std::fs::copy(entry.path(), destination).unwrap();
            }
        }
    }
    copy_tree(&root.path().join("issues"), &replacement.join("issues"));
    std::fs::remove_file(root.path().join("alias.md")).unwrap();
    std::os::unix::fs::symlink(replacement.join("map.md"), root.path().join("alias.md")).unwrap();
    let (_, retarget) = post(&h, &c, &format!("/api/maps/{map}/refresh"), "{}");
    assert!(
        retarget["map"]["unavailable"]
            .as_str()
            .unwrap()
            .contains("another location"),
        "{retarget}"
    );
    assert_eq!(
        retarget["map"]["snapshot"]["location"],
        tracked["snapshot"]["location"]
    );
}

#[test]
fn readable_alias_retarget_before_destination_edit_keeps_original_authority() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipping chmod-based partial-write injection: root bypasses directory permissions; run as an unprivileged user");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a");
    let b = root.path().join("b");
    planning_fixture(&a);
    planning_fixture(&b);
    std::fs::write(b.join("map.md"), "# Readable replacement\n").unwrap();
    let alias = root.path().join("alias.md");
    std::os::unix::fs::symlink(a.join("map.md"), &alias).unwrap();
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let endpoint = format!("/api/projects/{p}/maps");
    let (_, registered) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"host":"local","path":"alias.md","workstream_id":w}).to_string(),
    );
    let initial = registered["map"].clone();
    let map = initial["id"].as_str().unwrap();
    assert!(initial["unavailable"].is_null(), "{registered}");
    // Leave a genuine partial decision on A before its alias moves to readable B.
    let decision = serde_json::json!({"authority":decision_authority(&initial),"revision":initial["snapshot"]["revision"],"request_id":"return-to-original","answer":"Complete only the original source"});
    prepare_decision(&h, &c, &format!("/api/maps/{map}/decisions/5"), &decision);
    std::fs::write(a.join("map.md.drover-lock"), "").unwrap();
    let readonly = ReadOnlyDirectory::new(&a);
    let (_, partial) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &decision.to_string(),
    );
    drop(readonly);
    assert_eq!(partial["outcome"]["kind"], "uncertain", "{partial}");
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(b.join("map.md"), &alias).unwrap();
    // The submitted selector is unchanged. Editing a destination is not consent to B.
    let (_, changed) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"map_id":map,"host":"local","path":"alias.md","workstream_id":null})
            .to_string(),
    );
    assert_eq!(
        changed["map"]["location_binding"], initial["location_binding"],
        "{changed}"
    );
    assert_eq!(
        changed["map"]["registration_revision"],
        initial["registration_revision"]
    );
    assert!(changed["map"]["unavailable"].is_string());
    assert_eq!(
        changed["map"]["snapshot"]["location"],
        initial["snapshot"]["location"]
    );
    assert!(changed["map"]["default_workstream_id"].is_null());
    let (status,_)=post(&h,&c,"/api/source-launches/preview",&serde_json::json!({"request":{"kind":"map","map_id":map,"ticket":1},"options":{"workstream_id":w}}).to_string());
    assert_eq!(status, 400);
    let (_, blocked) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &decision.to_string(),
    );
    assert_eq!(blocked["outcome"]["kind"], "uncertain");
    assert!(!std::fs::read_to_string(b.join("issues/05-ticket.md"))
        .unwrap()
        .contains("## Answer"));
    // Returning to A recovers the original claim/decision identity without a new generation.
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(a.join("map.md"), &alias).unwrap();
    let (_, returned) = post(&h, &c, &format!("/api/maps/{map}/refresh"), "{}");
    assert!(returned["map"]["unavailable"].is_null());
    assert_eq!(
        returned["map"]["registration_revision"],
        initial["registration_revision"]
    );
    let (_, complete) = post(
        &h,
        &c,
        &format!("/api/maps/{map}/decisions/5"),
        &decision.to_string(),
    );
    assert_eq!(complete["outcome"]["kind"], "uncertain", "{complete}");
    assert_eq!(
        std::fs::read_to_string(a.join("issues/05-ticket.md"))
            .unwrap()
            .matches("Complete only the original source")
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(a.join("map.md"))
            .unwrap()
            .matches("Complete only the original source")
            .count(),
        0
    );
    // An explicitly selected B path is a real location update, retaining map identity.
    let (_, explicit) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"map_id":map,"host":"local","path":"b/map.md","workstream_id":w})
            .to_string(),
    );
    assert!(explicit["map"]["unavailable"].is_null(), "{explicit}");
    assert_eq!(explicit["map"]["id"], initial["id"]);
    assert_eq!(
        explicit["map"]["registration_revision"].as_u64(),
        Some(initial["registration_revision"].as_u64().unwrap() + 1)
    );
    assert_ne!(
        explicit["map"]["location_binding"],
        initial["location_binding"]
    );
    std::os::unix::fs::symlink(b.join("map.md"), root.path().join("b-alias.md")).unwrap();
    let (_, same) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"map_id":map,"host":"local","path":"b-alias.md","workstream_id":null})
            .to_string(),
    );
    assert!(same["map"]["unavailable"].is_null());
    assert_eq!(
        same["map"]["registration_revision"],
        explicit["map"]["registration_revision"]
    );
    assert!(get(&h, &c, "/api/run-summaries/v1")["runs"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(std::fs::read_to_string(b.join("issues/01-ticket.md"))
        .unwrap()
        .contains("Status: open"));
}

#[test]
fn initially_unreadable_unpinned_map_can_bind_on_first_successful_read() {
    let root = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let endpoint = format!("/api/projects/{p}/maps");
    let (_, first) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"host":"local","path":"map.md","workstream_id":w}).to_string(),
    );
    let map = first["map"]["id"].as_str().unwrap();
    assert!(first["map"]["location_binding"].is_null());
    assert!(first["map"]["unavailable"].is_string());
    planning_fixture(root.path());
    let (_, readable) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"map_id":map,"host":"local","path":"map.md","workstream_id":null})
            .to_string(),
    );
    assert!(readable["map"]["unavailable"].is_null(), "{readable}");
    assert!(readable["map"]["location_binding"].is_string());
    assert_eq!(
        readable["map"]["registration_revision"],
        first["map"]["registration_revision"]
    );
}

#[test]
fn retargeted_metadata_edit_preserves_ownership_and_explicit_relocation_checks_uniqueness() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a");
    let b = root.path().join("b");
    planning_fixture(&a);
    planning_fixture(&b);
    let alias = root.path().join("alias.md");
    std::os::unix::fs::symlink(a.join("map.md"), &alias).unwrap();
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let endpoint = format!("/api/projects/{p}/maps");
    let (_, first) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"host":"local","path":"alias.md","workstream_id":w}).to_string(),
    );
    let map = first["map"]["id"].as_str().unwrap();
    let (other, other_w) = planning_project(&h, &c, &b, "local");
    let other_map = register_synthetic_map(&h, &c, &other, &other_w, "local");
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(b.join("map.md"), &alias).unwrap();
    let (status, metadata) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"map_id":map,"host":"local","path":"alias.md","workstream_id":null})
            .to_string(),
    );
    assert_eq!(status, 200, "{metadata}");
    assert!(metadata["map"]["unavailable"].is_string());
    assert_eq!(
        metadata["map"]["location_binding"],
        first["map"]["location_binding"]
    );
    assert_eq!(
        metadata["map"]["registration_revision"],
        first["map"]["registration_revision"]
    );
    assert!(metadata["map"]["default_workstream_id"].is_null());
    let (status, _) = post(
        &h,
        &c,
        &endpoint,
        &serde_json::json!({"map_id":map,"host":"local","path":"b/map.md","workstream_id":w})
            .to_string(),
    );
    assert_eq!(status, 400);
    let data = get(&h, &c, "/api/planning");
    let still_owned = data["planning"]["maps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == other_map)
        .unwrap();
    assert!(still_owned["unavailable"].is_null());
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(a.join("map.md"), &alias).unwrap();
    let (_, returned) = post(&h, &c, &format!("/api/maps/{map}/refresh"), "{}");
    assert!(returned["map"]["unavailable"].is_null());
    assert_eq!(
        returned["map"]["registration_revision"],
        first["map"]["registration_revision"]
    );
}

#[test]
fn web_doctor_uses_the_existing_remote_spoke_route_and_claude_only_context() {
    let dir = tempfile::tempdir().unwrap();
    let spoke = start_spoke(&dir.path().join("spoke"), &[]);
    let state = dir.path().join("hub");
    let log = dir.path().join("ssh-args");
    let args = vec![
        "--host".into(),
        "linux=fakehost".into(),
        "--ssh-bin".into(),
        FAKE_SSH.into(),
        "--remote-drover".into(),
        env!("CARGO_BIN_EXE_drover").into(),
        "--spoke-socket".into(),
        spoke.socket.to_str().unwrap().into(),
    ];
    let h = start_args(
        &state,
        "demo",
        FAKE_HERDR,
        &[("FAKE_SSH_LOG", log.to_str().unwrap())],
        &args,
    );
    let c = login(&h);
    wait_until("remote diagnostic route", || {
        get(&h, &c, "/api/hosts")["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|host| host["id"] == "linux" && host["state"] == "connected")
    });
    let settings = get(&h, &c, "/api/settings");
    let response = get(&h, &c, "/api/diagnostics/linux");
    assert_eq!(response["ok"], true, "{response}");
    let checks = response["diagnostics"]["checks"].as_array().unwrap();
    assert!(checks.len() > 3, "{response}");
    for row in checks {
        assert_eq!(row["host"], "linux");
        assert_eq!(row["target"]["session"], "demo");
        if let Some(remedy) = row["remedy"].as_str() {
            assert!(remedy.starts_with("ssh 'fakehost'"), "{row}");
        }
    }
    assert!(checks.iter().any(|row| row["check"] == "claude version"));
    assert!(!checks
        .iter()
        .any(|row| row["check"] == "codex version" || row["check"] == "opencode version"));
    assert!(checks
        .iter()
        .any(|row| row["check"] == "SSH spoke connection"));
    assert_eq!(
        get(&h, &c, "/api/settings")["settings"]["revision"],
        settings["settings"]["revision"]
    );
    let transport = std::fs::read_to_string(log).unwrap();
    assert!(transport.contains("StrictHostKeyChecking=yes"));
    assert!(transport.contains("UpdateHostKeys=no"));
}

#[test]
fn remote_diagnostics_cap_checkouts_and_report_the_omission_like_the_local_path() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    for n in 0..(drover::MAX_CHECKOUTS + 1) {
        let checkout = r._dir.path().join(format!("checkout-{n:02}"));
        std::fs::create_dir_all(&checkout).unwrap();
        let (_, project) = post(
            &r.hub,
            &r.cookie,
            "/api/projects",
            &serde_json::json!({"name": format!("P{n}")}).to_string(),
        );
        let pid = project["project"]["id"].as_str().unwrap().to_string();
        assert_eq!(
            post(
                &r.hub,
                &r.cookie,
                &format!("/api/projects/{pid}/execution"),
                &serde_json::json!({"default_host":"linux","checkouts":{"linux":checkout}})
                    .to_string()
            )
            .0,
            200
        );
    }
    let response = get(&r.hub, &r.cookie, "/api/diagnostics/linux");
    assert_eq!(response["ok"], true, "{response}");
    let checks = response["diagnostics"]["checks"].as_array().unwrap();
    let rendered = response.to_string();
    assert!(
        !rendered.contains("older spoke") && !rendered.contains("Older spokes"),
        "{rendered}"
    );
    assert!(
        checks.iter().any(|c| c["check"] == "claude version"),
        "{rendered}"
    );
    assert_eq!(
        checks
            .iter()
            .filter(|c| c["check"]
                .as_str()
                .is_some_and(|n| n.starts_with("checkout /")))
            .count(),
        drover::MAX_CHECKOUTS
    );
    assert!(
        checks.iter().any(|c| c["check"] == "checkout limit"),
        "{rendered}"
    );
}

#[test]
fn remote_diagnostics_skip_an_over_long_checkout_path_and_report_the_omission() {
    let r = remote(&[]);
    wait_host(&r.hub, &r.cookie, "connect", |h| h["state"] == "connected");
    let normal = r._dir.path().join("normal-checkout");
    std::fs::create_dir_all(&normal).unwrap();
    let long = format!("/{}", "a".repeat(drover::MAX_PATH_BYTES));
    for (name, checkout) in [
        ("Normal", normal.to_str().unwrap()),
        ("Long", long.as_str()),
    ] {
        let (_, project) = post(
            &r.hub,
            &r.cookie,
            "/api/projects",
            &serde_json::json!({"name": name}).to_string(),
        );
        let pid = project["project"]["id"].as_str().unwrap().to_string();
        assert_eq!(
            post(
                &r.hub,
                &r.cookie,
                &format!("/api/projects/{pid}/execution"),
                &serde_json::json!({"default_host":"linux","checkouts":{"linux":checkout}})
                    .to_string()
            )
            .0,
            200
        );
    }
    let response = get(&r.hub, &r.cookie, "/api/diagnostics/linux");
    assert_eq!(response["ok"], true, "{response}");
    let checks = response["diagnostics"]["checks"].as_array().unwrap();
    let rendered = response.to_string();
    assert!(
        !rendered.contains("older spoke") && !rendered.contains("Older spokes"),
        "{rendered}"
    );
    assert!(
        checks.iter().any(|c| c["check"] == "claude version"),
        "{rendered}"
    );
    assert!(
        checks
            .iter()
            .any(|c| c["check"].as_str() == Some(&format!("checkout {}", normal.display()))),
        "{rendered}"
    );
    assert!(
        checks.iter().any(|c| c["check"] == "checkout path length"),
        "{rendered}"
    );
}

#[test]
fn web_doctor_has_structured_totals_exact_targets_and_refuses_unsupported_probes() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let probe_log = dir.path().join("diagnostic-calls");
    let herdr = dir.path().join("herdr");
    std::fs::write(&herdr,format!("#!/bin/sh\ncase \"$1\" in --version|integration) printf '%s\\n' \"$*\" >> '{}';; esac\nexec '{}' \"$@\"\n",probe_log.display(),FAKE_HERDR)).unwrap();
    std::fs::set_permissions(&herdr, std::fs::Permissions::from_mode(0o700)).unwrap();
    let h = start_bin(dir.path(), "demo", herdr.to_str().unwrap(), &[]);
    let c = login(&h);
    let response = get(&h, &c, "/api/diagnostics/local");
    assert_eq!(response["ok"], true, "{response}");
    let report = &response["diagnostics"];
    let checks = report["checks"].as_array().unwrap();
    for row in checks {
        assert_eq!(row["host"], "local");
        assert_eq!(row["target"]["session"], "demo");
        assert!(row["method"].as_str().unwrap().len() > 3);
        assert!(row["context"].as_str().unwrap().len() > 3);
        assert!(row["observed_ms"].as_u64().unwrap() > 0);
        assert_eq!(row["ok"], row["outcome"] == "pass");
    }
    for outcome in ["pass", "fail", "warn", "unable_to_determine"] {
        assert_eq!(
            report["totals"][outcome].as_u64().unwrap() as usize,
            checks
                .iter()
                .filter(|row| row["outcome"] == outcome)
                .count()
        );
    }
    assert!(checks.iter().any(|row| row["check"] == "MCP hub socket"));
    assert!(checks
        .iter()
        .any(|row| row["check"] == "service environment"));
    let before = std::fs::read(&probe_log).unwrap();
    let settings = get(&h, &c, "/api/settings");
    let mut config = settings["settings"]["stored"].clone();
    config["local_target"] = serde_json::json!({"backend":"core","session":"unsupported-demo","socket":null,"machine":null});
    let (_, saved) = post(
        &h,
        &c,
        "/api/settings",
        &serde_json::json!({"revision":settings["settings"]["revision"],"config":config})
            .to_string(),
    );
    assert_eq!(saved["ok"], true, "{saved}");
    let refused = get(&h, &c, "/api/diagnostics/local");
    assert_eq!(refused["diagnostics"]["checks"][0]["outcome"], "fail");
    assert_eq!(
        refused["diagnostics"]["checks"][0]["target"]["backend"],
        "core"
    );
    assert_eq!(
        std::fs::read(probe_log).unwrap(),
        before,
        "unsupported target must not invoke a fallback probe"
    );
}

#[test]
fn doctor_reports_missing_dependencies_checkouts_and_mcp_connections_without_writes() {
    let dir = tempfile::tempdir().unwrap();
    let authentication = synthetic_authentication();
    let output = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args([
            "doctor",
            "--cli",
            "claude",
            "--herdr-bin",
            "/nonexistent-herdr",
            "--checkout",
            "/nonexistent-checkout",
            "--socket",
            "/nonexistent-hub",
            "--run",
            "missing",
        ])
        .env(
            "PATH",
            synthetic_authentication_path(authentication.path(), &[]),
        )
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let checks: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let check = |name: &str| {
        checks
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == name)
            .unwrap()
            .clone()
    };
    for name in [
        "herdr version",
        "herdr connection",
        "Herdr integration status",
        "checkout /nonexistent-checkout",
        "MCP hub socket",
        "MCP run scope",
    ] {
        assert_eq!(check(name)["ok"], false, "{name}");
    }
    assert!(check("Herdr integration status")["detail"]
        .as_str()
        .unwrap()
        .contains("nonexistent-herdr"));
    assert!(
        !checks
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["check"] == "claude session integration"),
        "a failed query cannot diagnose an individual integration"
    );
    assert_eq!(check("MCP stdio protocol")["ok"], true);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn recover_cli_needs_only_surviving_ledger_and_never_creates_daemon_state() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = ledger_file(dir.path());
    let record = serde_json::json!({"id":"synthetic","at_ms":1,"kind":"artifact_reported","actor":"agent","project_id":"p","project_name":"Synthetic project","workstream_id":"w","workstream_name":"Released work","run_id":"run","artifact_id":"a","reference":"https://example.org/published-plan","outcome":null});
    std::fs::write(&ledger, format!("{record}\n{{torn-tail")).unwrap();
    let before = std::fs::read(&ledger).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["recover", "--ledger"])
        .arg(&ledger)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outline: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(outline["projects"]["p"]["names"][0], "Synthetic project");
    assert_eq!(
        outline["projects"]["p"]["workstreams"]["w"]["references"][0],
        "https://example.org/published-plan"
    );
    assert_eq!(std::fs::read(&ledger).unwrap(), before);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn doctor_fix_runs_the_herdr_integration_fix_and_keeps_stdout_the_recheck_array() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("installed");
    let herdr = dir.path().join("herdr");
    std::fs::write(
        &herdr,
        format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n\"--version \") echo 'herdr 0.9.5';;\n\"integration status\") if [ -f '{m}' ]; then echo 'claude: current (synthetic)'; else echo 'claude: missing'; fi;;\n\"integration install\") test \"$3\" = claude && : > '{m}';;\n*) exit 1;;\nesac\n",
            m = marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&herdr, std::fs::Permissions::from_mode(0o700)).unwrap();
    let authentication = synthetic_authentication();
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["doctor", "--cli", "claude", "--herdr-bin"])
            .arg(&herdr)
            .args(extra)
            .env(
                "PATH",
                synthetic_authentication_path(authentication.path(), &[]),
            )
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let integration = |out: &std::process::Output| {
        let checks: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        checks
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == "claude session integration")
            .unwrap()
            .clone()
    };
    let plain = run(&[]);
    assert_eq!(integration(&plain)["outcome"], "fail");
    assert!(!marker.exists(), "plain doctor is read-only");
    let dry = run(&["--fix", "--dry-run"]);
    assert!(!marker.exists(), "dry run changes nothing");
    assert!(String::from_utf8_lossy(&dry.stderr).contains("would run"));
    assert_eq!(integration(&dry)["outcome"], "fail");
    let fixed = run(&["--fix"]);
    let stderr = String::from_utf8_lossy(&fixed.stderr);
    assert!(marker.exists(), "{stderr}");
    assert!(
        stderr.contains("integration' 'install' 'claude'"),
        "{stderr}"
    );
    assert!(
        stderr.contains("Before") && stderr.contains("After"),
        "{stderr}"
    );
    let after = integration(&fixed);
    assert_eq!(after["outcome"], "pass");
    let before = integration(&plain);
    let keys = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&before), keys(&after), "no new stdout fields");
    assert!(
        run(&["--yes"]).status.code() == Some(2),
        "--yes requires --fix"
    );
}

#[test]
fn doctor_fix_vendor_installer_is_gated_probes_install_locations_and_never_runs_here() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let herdr = bin.join("herdr");
    std::fs::write(
        &herdr,
        "#!/bin/sh\ncase \"$1 $2\" in\n\"--version \") echo 'herdr 0.9.5';;\n\"integration status\") echo 'claude: current (synthetic)';;\n*) exit 1;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&herdr, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Fake HOME: nothing real is probed, installed or written. PATH holds only
    // the fake Herdr, so claude is missing from PATH.
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["doctor", "--cli", "claude", "--herdr-bin"])
            .arg(&herdr)
            .args(extra)
            .env("PATH", &bin)
            .env("HOME", &home)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let claude_version = |out: &std::process::Output| {
        let checks: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        checks
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["check"] == "claude version")
            .unwrap()
            .clone()
    };
    // probe-missing, no --yes: the exact installer is printed and skipped.
    let plain = run(&[]);
    assert_eq!(claude_version(&plain)["outcome"], "fail");
    assert!(
        !String::from_utf8_lossy(&plain.stderr).contains("$ "),
        "plain doctor runs nothing"
    );
    let skipped = run(&["--fix"]);
    let stderr = String::from_utf8_lossy(&skipped.stderr);
    assert!(stderr.contains("https://claude.ai/install.sh"), "{stderr}");
    assert!(stderr.contains("skipped, needs --yes"), "{stderr}");
    assert_eq!(claude_version(&skipped)["outcome"], "fail");
    // --dry-run with --yes shows what would run and runs nothing.
    let dry = run(&["--fix", "--yes", "--dry-run"]);
    let stderr = String::from_utf8_lossy(&dry.stderr);
    assert!(stderr.contains("would run: 'bash' '-c'"), "{stderr}");
    assert!(std::fs::read_dir(&home).unwrap().next().is_none());
    // An unusable HOME never installs blind, even with --yes.
    for bad in [None, Some(""), Some("relative/home")] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
        command
            .args(["doctor", "--cli", "claude", "--fix", "--yes", "--herdr-bin"])
            .arg(&herdr)
            .env("PATH", &bin)
            .current_dir(dir.path());
        match bad {
            Some(value) => command.env("HOME", value),
            None => command.env_remove("HOME"),
        };
        let out = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr
                .contains("skipped, cannot probe install locations: HOME is not an absolute path"),
            "{stderr}"
        );
        assert!(
            !stderr.contains("  ok") && !stderr.contains("failed ("),
            "{stderr}"
        );
    }
    // probe-found: an executable at a fixed install location is reported, not installed.
    let installed = home.join(".local/bin/claude");
    std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
    std::fs::write(&installed, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&installed, std::fs::Permissions::from_mode(0o755)).unwrap();
    let found = run(&["--fix", "--yes"]);
    let stderr = String::from_utf8_lossy(&found.stderr);
    assert!(stderr.contains("installed but not on PATH"), "{stderr}");
    assert!(stderr.contains(installed.to_str().unwrap()), "{stderr}");
    assert!(!stderr.contains("curl"), "{stderr}");
    assert_eq!(claude_version(&found)["outcome"], "fail");
}

#[test]
fn doctor_fix_dry_run_never_creates_or_locks_a_state_directory() {
    // Covers: --fix --dry-run with --state-dir must not create the directory
    // (the PATH-refresh blocker probe is lazy and skipped on a dry run), and a
    // state without a service plans no refresh. Nothing reaches launchd/systemd.
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("typo");
    for extra in [&["--dry-run"][..], &["--yes", "--dry-run"][..]] {
        let out = Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["doctor", "--cli", "claude", "--fix"])
            .args(extra)
            .arg("--state-dir")
            .arg(&missing)
            .env("PATH", root.path())
            .env("HOME", root.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !missing.exists(),
            "{extra:?} created the state dir: {stderr}"
        );
        assert!(!stderr.contains("'service' 'uninstall'"), "{stderr}");
    }
}

fn doctor_output(args: &[&str]) -> serde_json::Value {
    let authentication = synthetic_authentication();
    let output = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args([
            "doctor",
            "--cli",
            "claude",
            "--herdr-bin",
            FAKE_HERDR,
            "--herdr-session",
            "demo",
        ])
        .env(
            "PATH",
            synthetic_authentication_path(authentication.path(), &[]),
        )
        .args(args)
        .output()
        .unwrap();
    serde_json::from_slice(&output.stdout).unwrap()
}
#[test]
fn version_and_doctor_report_the_build_label() {
    // Real: the compiled binary and the label its build script recorded.
    let label = env!("DROVER_BUILD_LABEL");
    let version = Command::new(env!("CARGO_BIN_EXE_drover"))
        .arg("--version")
        .output()
        .unwrap();
    let version = String::from_utf8(version.stdout).unwrap();
    assert!(version.contains(label), "{version}");
    let checks = doctor_output(&[]);
    let build = diagnostic(&checks, "Drover build");
    assert_eq!(build["ok"], true);
    assert!(build["detail"].as_str().unwrap().contains(label), "{build}");
    assert!(build["target"].is_null(), "{build}");
    let probe = diagnostic(&checks, "standalone TUI probe target");
    assert_eq!(probe["target"]["session"], "demo", "{probe}");
}

fn diagnostic<'a>(checks: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    checks
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == name)
        .unwrap()
}

#[test]
fn doctor_hub_connectivity_does_not_depend_on_herdr_snapshot_latency() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let slow = dir.path().join("slow-herdr");
    std::fs::write(
        &slow,
        format!(
            "#!/bin/sh\nif [ \"$3 $4\" = 'api snapshot' ]; then sleep 6; fi\nexec '{}' \"$@\"\n",
            FAKE_HERDR
        ),
    )
    .unwrap();
    std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    let w = store.create_workstream(&p.id, "W").unwrap();
    let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    store
        .update_run(&run.id, |r| r.status = drover::state::RunStatus::Running)
        .unwrap();
    drop(store);
    let _hub = start_bin(dir.path(), "demo", slow.to_str().unwrap(), &[]);
    let start = Instant::now();
    let checks = doctor_output(&["--socket", hub_socket(dir.path()).to_str().unwrap()]);
    assert_eq!(
        diagnostic(&checks, "MCP hub socket")["ok"],
        true,
        "{checks}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "hub connectivity waited for Herdr"
    );
}

#[test]
fn doctor_distinguishes_mcp_prerequisites_from_run_scoped_report_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes.json");
    write_pane_snapshot(&panes, launched_snapshot()).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let failed_cwd = dir.path().join("no-tab");
    std::fs::create_dir(&failed_cwd).unwrap();
    let (_, failed) = launch(&h, &cookie, &ws, failed_cwd.to_str().unwrap());
    assert_eq!(failed["run"]["status"], "failed");
    let socket = hub_socket(dir.path());
    let failed_checks = doctor_output(&[
        "--socket",
        socket.to_str().unwrap(),
        "--run",
        failed["run"]["id"].as_str().unwrap(),
    ]);
    assert_eq!(diagnostic(&failed_checks, "MCP hub socket")["ok"], true);
    assert_eq!(diagnostic(&failed_checks, "MCP stdio protocol")["ok"], true);
    assert_eq!(diagnostic(&failed_checks, "MCP run scope")["ok"], false);
    assert_eq!(
        diagnostic(&failed_checks, "MCP run report evidence")["ok"],
        false
    );
    let (_, running) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run = running["run"]["id"].as_str().unwrap();
    let args = ["--socket", socket.to_str().unwrap(), "--run", run];
    assert_eq!(
        diagnostic(&doctor_output(&args), "MCP run report evidence")["ok"],
        false
    );
    let cfg = dir.path().join("state/mcp").join(format!("{run}.json"));
    let mut bridge = McpClient::from_config(cfg.to_str().unwrap());
    assert!(
        !bridge
            .tool(
                "drover_report_status",
                serde_json::json!({"message":"synthetic report evidence"})
            )
            .0
    );
    let checks = doctor_output(&args);
    let evidence = diagnostic(&checks, "MCP run report evidence");
    assert_eq!(evidence["ok"], true);
    assert!(evidence["detail"].as_str().unwrap().contains("last-known"));
    assert!(evidence["detail"]
        .as_str()
        .unwrap()
        .contains("current CLI attachment remains unverified"));
}

#[test]
fn doctor_displays_stored_core_and_pinned_tui_targets_separately_from_its_probe() {
    use drover::herdr::{HerdrBackend, HerdrTarget};
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("Target diagnostics").unwrap();
    let ws = store.create_workstream(&project.id, "Runs").unwrap();
    let core = store
        .create_run(&ws.id, "codex", "/tmp", "core-demo")
        .unwrap();
    let pinned = store
        .create_run(&ws.id, "codex", "/tmp", "pinned-elsewhere")
        .unwrap();
    let missing = store.create_run(&ws.id, "codex", "/tmp", "demo").unwrap();
    store
        .update_run(&core.id, |run| {
            run.herdr_target = Some(HerdrTarget {
                backend: HerdrBackend::Core,
                session: "core-demo".into(),
                socket: Some("/tmp/core-demo.sock".into()),
                machine: None,
            });
            run.status = drover::state::RunStatus::Running;
        })
        .unwrap();
    store
        .update_run(&pinned.id, |run| {
            run.status = drover::state::RunStatus::Running
        })
        .unwrap();
    store
        .update_run(&missing.id, |run| {
            run.herdr_target = None;
            run.status = drover::state::RunStatus::Running;
        })
        .unwrap();
    drop(store);
    let _hub = start(dir.path(), "demo");
    let socket = hub_socket(dir.path());
    let inspect = |run: Option<&str>| {
        let authentication = synthetic_authentication();
        let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
        command
            .env(
                "PATH",
                synthetic_authentication_path(authentication.path(), &[]),
            )
            .args([
                "doctor",
                "--cli",
                "codex",
                "--herdr-bin",
                FAKE_HERDR,
                "--socket",
                socket.to_str().unwrap(),
            ]);
        if let Some(run) = run {
            command.args(["--run", run]);
        }
        let output = command.output().unwrap();
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let checks = inspect(Some(&core.id));
    let target = diagnostic(&checks, "run Herdr target");
    assert_eq!(target["ok"], false);
    let detail = target["detail"].as_str().unwrap();
    for expected in ["core", "core-demo", "/tmp/core-demo.sock", "unsupported"] {
        assert!(detail.contains(expected), "{checks}");
    }
    assert_eq!(diagnostic(&checks, "run target verification")["ok"], false);
    let probe = diagnostic(&checks, "standalone TUI probe target")["detail"]
        .as_str()
        .unwrap();
    assert!(
        probe.contains("session default") && probe.contains("does not identify or retarget"),
        "{checks}"
    );
    let checks = inspect(Some(&pinned.id));
    assert!(
        diagnostic(&checks, "run Herdr target")["detail"]
            .as_str()
            .unwrap()
            .contains("pinned-elsewhere"),
        "{checks}"
    );
    assert_eq!(diagnostic(&checks, "run target verification")["ok"], false);
    assert!(
        diagnostic(&checks, "run target verification")["detail"]
            .as_str()
            .unwrap()
            .contains("differs"),
        "{checks}"
    );
    let checks = inspect(Some(&missing.id));
    assert_eq!(diagnostic(&checks, "run Herdr target")["ok"], false);
    assert!(diagnostic(&checks, "run Herdr target")["detail"]
        .as_str()
        .unwrap()
        .contains("no standalone probe target was substituted"));
    let checks = inspect(None);
    assert!(
        diagnostic(&checks, "hub Herdr target: local")["detail"]
            .as_str()
            .unwrap()
            .contains("demo"),
        "{checks}"
    );
}

#[test]
fn doctor_rejects_a_listable_checkout_that_cannot_be_traversed() {
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let checkout = dir.path().join("list-only");
    std::fs::create_dir(&checkout).unwrap();
    std::fs::set_permissions(&checkout, std::fs::Permissions::from_mode(0o444)).unwrap();
    let authentication = synthetic_authentication();
    let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
    command
        .env(
            "PATH",
            synthetic_authentication_path(authentication.path(), &[]),
        )
        .args([
            "doctor",
            "--cli",
            "claude",
            "--herdr-bin",
            "/nonexistent-herdr",
            "--checkout",
        ])
        .arg(&checkout);
    if unsafe { libc::geteuid() } == 0 {
        // Keep the explicitly unprivileged child on synthetic executables too.
        std::fs::set_permissions(
            authentication.path(),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        for cli in ["claude", "codex", "opencode"] {
            std::fs::set_permissions(
                authentication.path().join(cli),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        command.uid(65534).gid(65534);
    }
    let output = command.output().unwrap();
    std::fs::set_permissions(&checkout, std::fs::Permissions::from_mode(0o755)).unwrap();
    let checks: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        diagnostic(&checks, &format!("checkout {}", checkout.display()))["ok"],
        false
    );
}

#[test]
fn doctor_ssh_forces_host_verification_without_enrolling_or_updating_keys() {
    let dir = tempfile::tempdir().unwrap();
    let spoke = start_spoke(&dir.path().join("spoke"), &[]);
    let log = dir.path().join("ssh-args");
    use std::os::unix::fs::PermissionsExt;
    let known_hosts = dir.path().join("known_hosts");
    let original = "fakehost ssh-ed25519 SYNTHETIC_KEY\n";
    std::fs::write(&known_hosts, original).unwrap();
    let ssh = dir.path().join("ssh");
    std::fs::write(
        &ssh,
        format!(
            "#!/bin/sh\nexec '{}' -o 'UserKnownHostsFile={}' \"$@\"\n",
            FAKE_SSH,
            known_hosts.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let authentication = synthetic_authentication();
    let output = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args([
            "doctor",
            "--cli",
            "claude",
            "--herdr-bin",
            FAKE_HERDR,
            "--herdr-session",
            "demo",
            "--host",
            "fakehost",
            "--ssh-bin",
            ssh.to_str().unwrap(),
            "--remote-drover",
            env!("CARGO_BIN_EXE_drover"),
            "--spoke-socket",
        ])
        .arg(&spoke.socket)
        .env(
            "PATH",
            synthetic_authentication_path(authentication.path(), &[]),
        )
        .env("FAKE_SSH_LOG", &log)
        .output()
        .unwrap();
    let checks: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(diagnostic(&checks, "SSH spoke connection")["ok"], true);
    // Real spoke process from this same binary, over the synthetic ssh stand-in.
    let detail = diagnostic(&checks, "SSH spoke connection")["detail"]
        .as_str()
        .unwrap();
    let label = env!("DROVER_BUILD_LABEL");
    assert!(
        detail.contains(&format!("Spoke build: {label}; hub build: {label}")),
        "{detail}"
    );
    assert_eq!(diagnostic(&checks, "herdr version")["ok"], true);
    assert_eq!(
        diagnostic(&checks, "claude session integration")["ok"],
        true
    );
    let args = std::fs::read_to_string(log).unwrap();
    assert!(args.contains("-o StrictHostKeyChecking=yes"));
    assert!(args.contains("-o UpdateHostKeys=no"));
    assert!(args.contains(&format!("UserKnownHostsFile={}", known_hosts.display())));
    assert_eq!(
        std::fs::read_to_string(known_hosts).unwrap(),
        original,
        "doctor changed SSH trust"
    );
}

#[test]
fn confirmed_lost_start_must_deliver_the_never_attempted_map_seed() {
    lost_start_first_prompt(false);
}

#[test]
fn a_lost_reply_after_a_pane_busy_refusal_reconciles_to_failed() {
    // F2b #4: the live path records agent_pane_busy as "Agent was not started".
    let r = remote(&[
        ("FAKE_HERDR_PANE_BUSY", "1"),
        ("FAKE_HERDR_START_DELAY", "3"),
    ]);
    wait_host(&r.hub, &r.cookie, "remote connected", |v| {
        v["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (st, v) = remote_launch(&r.hub, &r.cookie, &ws, r._dir.path().to_str().unwrap());
    assert_eq!(st, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("start attempted on spoke", || {
        count(&r.spoke_log, "agent start") == 1
    });
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_until("lost start unknown", || {
        run_view(&r.hub, &r.cookie, &id)["status"] == "unknown"
    });
    let journal_path = r._dir.path().join("spoke/journal.json");
    wait_until("durable busy refusal", || {
        std::fs::read(&journal_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .is_some_and(|j| j[format!("{id}:start")]["reply"]["ok"] == false)
    });
    std::fs::remove_file(&r.down).unwrap();
    wait_until("refusal reconciles to failed", || {
        let v = run_view(&r.hub, &r.cookie, &id);
        v["status"] == "failed"
            && v["detail"]
                .as_str()
                .is_some_and(|d| d.contains("Agent was not started"))
    });
    assert_eq!(count(&r.spoke_log, "agent start"), 1);
}

#[test]
fn confirmed_start_with_held_prompt_reply_is_not_repeated_after_restart() {
    lost_start_first_prompt(true);
}

fn lost_start_first_prompt(hold_prompt_reply: bool) {
    let mut r = remote(&[("FAKE_HERDR_START_DELAY", "3")]);
    let hold = r._dir.path().join("hold-prompt");
    if hold_prompt_reply {
        std::fs::write(&hold, "hold successful prompt reply").unwrap();
        r.hub.child.kill().unwrap();
        r.hub.child.wait().unwrap();
        r.hub = start_remote_hub(
            &r._dir.path().join("hub"),
            &r.spoke,
            &[
                ("FAKE_SSH_DOWN", r.down.to_str().unwrap()),
                ("FAKE_SSH_PIDFILE", r.pids.to_str().unwrap()),
                ("FAKE_SSH_PROMPT_HOLD", hold.to_str().unwrap()),
            ],
        );
        r.cookie = login(&r.hub);
    }
    let mut snapshot = json(launched_snapshot());
    snapshot["result"]["panes"][0]["agent_session"] =
        serde_json::json!("confirmed-seed-conversation");
    write_pane_snapshot(&r.panes, snapshot.to_string()).unwrap();
    wait_host(&r.hub, &r.cookie, "remote connected", |v| {
        v["state"] == "connected"
    });
    let checkout = r._dir.path().join("map-checkout");
    planning_fixture(&checkout);
    let (p, w) = planning_project(&r.hub, &r.cookie, &checkout, "linux");
    let map = register_synthetic_map(&r.hub, &r.cookie, &p, &w, "linux");
    let expected = map_preview(&r.hub, &r.cookie, &map, 1);
    let frozen_prompt = expected["settings"]["final_prompt"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, v) = post(
        &r.hub,
        &r.cookie,
        "/api/source-launches",
        &serde_json::json!({"request_id":"first-seed-proof","expected":expected}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap();
    wait_until("start accepted on spoke", || {
        count(&r.spoke_log, "agent start") == 1
    });
    std::fs::write(&r.down, "").unwrap();
    cut_relays(&r.pids);
    wait_until("lost start unknown", || {
        run_view(&r.hub, &r.cookie, id)["status"] == "unknown"
    });
    let journal_path = r._dir.path().join("spoke/journal.json");
    wait_until("durable successful start with native session", || {
        let Ok(bytes) = std::fs::read(&journal_path) else {
            return false;
        };
        let Ok(j) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return false;
        };
        let entry = &j[format!("{id}:start")];
        entry["reply"]["ok"] == true && entry["reply"]["data"]["agent_session"].is_string()
    });
    assert_eq!(count(&r.spoke_log, "agent prompt"), 0);
    std::fs::remove_file(&r.down).unwrap();
    wait_host(&r.hub, &r.cookie, "same host recovers", |v| {
        v["state"] == "connected"
    });
    wait_until("same recorded conversation reconciles", || {
        let v = run_view(&r.hub, &r.cookie, id);
        v["status"] == "running" && v["verification"]["state"] == "verified"
    });
    assert!(
        std::fs::read_to_string(checkout.join("issues/01-ticket.md"))
            .unwrap()
            .contains("Drover claim: first-seed-proof")
    );
    assert_eq!(count(&r.spoke_log, "tab create"), 1);
    assert_eq!(count(&r.spoke_log, "agent start"), 1);
    eprintln!("PROVEN confirmed same-conversation start; one tab/start; retained exact claim; prompt calls={} outcome={}",count(&r.spoke_log,"agent prompt"),run_view(&r.hub,&r.cookie,id)["launch_prompt_outcome"]);
    if hold_prompt_reply {
        wait_until("successful first prompt reply held", || {
            hold.with_extension("observed").exists()
        });
        assert_eq!(count(&r.spoke_log, "agent prompt"), 1);
        assert_eq!(
            run_view(&r.hub, &r.cookie, id)["launch_prompt_outcome"],
            "sending"
        );
    } else {
        wait_until("never-attempted frozen exact-ticket seed", || {
            count(&r.spoke_log, "agent prompt") == 1
                && run_view(&r.hub, &r.cookie, id)["launch_prompt_outcome"] == "submitted"
        });
    }
    assert!(std::fs::read_to_string(&r.spoke_log)
        .unwrap()
        .contains(&frozen_prompt));
    r.hub.child.kill().unwrap();
    r.hub.child.wait().unwrap();
    if hold_prompt_reply {
        std::fs::remove_file(&hold).unwrap();
        cut_relays(&r.pids);
    }
    r.hub = start_remote_hub(&r._dir.path().join("hub"), &r.spoke, &[]);
    r.cookie = login(&r.hub);
    wait_host(&r.hub, &r.cookie, "restarted host connected", |v| {
        v["state"] == "connected"
    });
    std::thread::sleep(Duration::from_millis(1250));
    assert_eq!(
        run_view(&r.hub, &r.cookie, id)["launch_prompt_outcome"],
        if hold_prompt_reply {
            "delivery_unknown"
        } else {
            "submitted"
        }
    );
    assert_eq!(count(&r.spoke_log, "agent prompt"), 1);
    assert_eq!(count(&r.spoke_log, "tab create"), 1);
    assert_eq!(count(&r.spoke_log, "agent start"), 1);
}

#[test]
fn startup_resumes_only_never_attempted_first_prompts_with_recorded_native_identity() {
    use drover::state::{InputOutcome, RunStatus, Store};
    let cases = [
        (None, Some("recorded"), "recorded", true),
        (
            Some(InputOutcome::Sending),
            Some("recorded"),
            "recorded",
            false,
        ),
        (
            Some(InputOutcome::Submitted),
            Some("recorded"),
            "recorded",
            false,
        ),
        (
            Some(InputOutcome::DeliveryUnknown),
            Some("recorded"),
            "recorded",
            false,
        ),
        (
            Some(InputOutcome::Confirmed),
            Some("recorded"),
            "recorded",
            false,
        ),
        (
            Some(InputOutcome::Conflicted),
            Some("recorded"),
            "recorded",
            false,
        ),
        (None, None, "unproven", false),
        (None, Some("recorded"), "replacement", false),
    ];
    for (outcome, recorded, observed, should_submit) in cases {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let panes = dir.path().join("panes");
        write_pane_snapshot(&panes,serde_json::json!({"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":observed,"agent_status":"idle"}]}).to_string()).unwrap();
        let mut store = Store::open(state_file(dir.path())).unwrap();
        let p = store.create_project("P").unwrap();
        let ws = store.create_workstream(&p.id, "W").unwrap();
        store
            .configure_project(
                &p.id,
                Some("local".into()),
                [("local".into(), dir.path().to_str().unwrap().into())].into(),
            )
            .unwrap();
        let workflow = store
            .save_workflow(
                &p.id,
                None,
                drover::workflow::WorkflowFields {
                    name: "Frozen task".into(),
                    instructions: "Original frozen instructions".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        let options = drover::workflow::LaunchOptions {
            workflow_id: workflow.id.clone(),
            prompt: "Exact original task".into(),
            ..Default::default()
        };
        let expected = drover::workflow::resolve(&store.data, &ws.id, &options).unwrap();
        let frozen = expected.final_prompt.clone();
        let (run, _) = store
            .create_workflow_run("startup-first-prompt", expected, "demo", &options)
            .unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.pane_id = Some("w1:p9".into());
                r.terminal_id = Some("term_new".into());
                r.agent_session = recorded.map(str::to_string);
                r.launch_prompt_outcome = outcome;
            })
            .unwrap();
        // The persisted confirmation owns the old task even after its workflow changes.
        store
            .save_workflow(
                &p.id,
                Some(&workflow.id),
                drover::workflow::WorkflowFields {
                    name: "Edited task".into(),
                    instructions: "Must never replace the original".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        drop(store);
        let envs = [
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ];
        let mut h = start_with(dir.path(), "demo", &envs);
        let cookie = login(&h);
        if should_submit {
            wait_until("startup first prompt", || {
                run_view(&h, &cookie, &run.id)["launch_prompt_outcome"] == "submitted"
            });
            assert_eq!(count(&log, "agent prompt"), 1);
            let calls = std::fs::read_to_string(&log).unwrap();
            assert!(calls.contains(&frozen));
            assert!(!calls.contains("Must never replace"));
            h.child.kill().unwrap();
            h.child.wait().unwrap();
            drop(h);
            h = start_with(dir.path(), "demo", &envs);
            let cookie = login(&h);
            assert_eq!(
                run_view(&h, &cookie, &run.id)["launch_prompt_outcome"],
                "submitted"
            );
        }
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(
            count(&log, "agent prompt"),
            usize::from(should_submit),
            "{outcome:?}/{recorded:?}/{observed}"
        );
        assert_eq!(count(&log, "tab create"), 0);
        assert_eq!(count(&log, "agent start"), 0);
    }
}

#[test]
fn failed_starting_save_releases_claim_without_any_herdr_attempt() {
    source_save_failure_releases_claim("TEST_FAIL_STARTING_SAVE");
}

#[test]
fn failed_claimed_save_releases_claim_without_any_herdr_attempt() {
    source_save_failure_releases_claim("TEST_FAIL_CLAIMED_SAVE");
}

fn source_save_failure_releases_claim(fail_stage: &str) {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let armed = dir.path().join("armed");
    let log = dir.path().join("calls");
    let hub_dir = dir.path().join("hub");
    let h = start_with(
        &hub_dir,
        "demo",
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            (fail_stage, armed.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ],
    );
    let c = login(&h);
    let root = dir.path().join("checkout");
    planning_fixture(&root);
    let (p, w) = planning_project(&h, &c, &root, "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let expected = map_preview(&h, &c, &map, 1);
    std::fs::write(&armed, "fail the Starting intent rename").unwrap();
    let (status, reply) = post(
        &h,
        &c,
        "/api/source-launches",
        &serde_json::json!({"request_id":"starting-save-fault", "expected":expected}).to_string(),
    );
    assert!(!armed.exists(), "the Starting write must actually fail");
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["run"]["status"], "failed");
    if fail_stage == "TEST_FAIL_CLAIMED_SAVE" {
        assert_eq!(reply["run"]["source_stage"], "released", "{reply}");
    }
    wait_until("failed Starting claim released", || {
        std::fs::read_to_string(root.join("issues/01-ticket.md"))
            .unwrap()
            .contains("Status: open")
    });
    assert_eq!(count(&log, "tab create"), 0);
    assert_eq!(count(&log, "agent start"), 0);
}

#[test]
fn second_hub_refusal_does_not_mutate_a_live_launch() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_TAB_DELAY", "10"),
        ],
    );
    let c = login(&h);
    let w = workstream(&h, &c);
    let (status, run) = post(
        &h,
        &c,
        &format!("/api/workstreams/{w}/runs"),
        r#"{"cwd":"/tmp"}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(run["run"]["status"], "launching");
    wait_until("launching tab", || count(&log, "tab create") == 1);
    let state = std::fs::read(state_file(dir.path())).unwrap();
    let ledger = std::fs::read(ledger_file(dir.path())).unwrap();
    let mut second = Command::new(env!("CARGO_BIN_EXE_drover"));
    second
        .args(["hub", "--state-dir"])
        .arg(dir.path())
        .arg("--socket")
        .arg(dir.path().join("second.sock"))
        .args([
            "--listen",
            "127.0.0.1:0",
            "--herdr-session",
            "demo",
            "--herdr-bin",
            FAKE_HERDR,
        ]);
    let stderr = failed_start_stderr(&mut second, "second hub with a different socket");
    assert!(stderr.contains("a hub daemon is already using"), "{stderr}");
    assert_eq!(std::fs::read(state_file(dir.path())).unwrap(), state);
    assert_eq!(std::fs::read(ledger_file(dir.path())).unwrap(), ledger);
}

#[test]
fn state_files_are_private_under_umask_022() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("hub");
    let h = start_with(&dir, "demo", &[("TEST_UMASK_022", "1")]);
    let c = login(&h);
    workstream(&h, &c);
    assert_eq!(
        std::fs::metadata(state_file(&dir))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

fn filesystem_fault_shim(dir: &std::path::Path) -> std::path::PathBuf {
    let shim = dir.join("save-fault.so");
    let mut cc = Command::new("cc");
    cc.args(if cfg!(target_os = "macos") {
        vec!["-dynamiclib"]
    } else {
        vec!["-shared", "-fPIC"]
    });
    assert!(cc
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/fail-starting-save.c"
        ))
        .arg("-o")
        .arg(&shim)
        .status()
        .unwrap()
        .success());
    shim
}

#[test]
fn stalled_workflow_checkout_does_not_block_live_owner_requests() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let checkout = root.join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    let state = dir.path().join("hub");
    std::fs::create_dir(&state).unwrap();
    let mut store = open_store(&state);
    let p = store.create_project("P").unwrap();
    let w = store.create_workstream(&p.id, "W").unwrap();
    store
        .configure_project(
            &p.id,
            Some("local".into()),
            [("local".into(), checkout.to_str().unwrap().into())].into(),
        )
        .unwrap();
    let workflow = store
        .save_workflow(
            &p.id,
            None,
            drover::workflow::WorkflowFields {
                name: "Task".into(),
                instructions: "Do the task".into(),
                ..Default::default()
            },
        )
        .unwrap();
    drop(store);
    let shim = filesystem_fault_shim(dir.path());
    let h = start_with(
        &state,
        "demo",
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_FS_STALL_PATH", checkout.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    std::thread::scope(|scope| {
        let preview = scope.spawn(|| {
            post(
                &h,
                &cookie,
                &format!("/api/workstreams/{}/preview", w.id),
                &serde_json::json!({"workflow_id":workflow.id,"prompt":"Task"}).to_string(),
            )
        });
        wait_until("checkout stall to begin", || {
            root.join("checkout.entered").exists()
        });
        let started = Instant::now();
        get(&h, &cookie, "/api/overview");
        let elapsed = started.elapsed();
        std::fs::write(root.join("checkout.release"), "release").unwrap();
        let (status, reply) = preview.join().unwrap();
        assert_eq!(status, 200, "{reply}");
        assert!(
            elapsed < Duration::from_millis(500),
            "checkout stat blocked live requests for {elapsed:?}"
        );
    });
}

#[test]
fn owner_artifact_attach_and_reattach_reject_classification_from_a_retargeted_alias() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let doc = root.join("doc-a.md");
    let map = root.join("map-b.md");
    let alias = root.join("alias.md");
    std::fs::write(&doc, "# A generic document\n").unwrap();
    std::fs::write(&map, "# A map\nLabel: wayfinder:map\n").unwrap();
    symlink(&doc, &alias).unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let h = start_with(
        &root.join("hub"),
        "demo",
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_ARTIFACT_CLASSIFY_ALIAS", alias.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let project = get(&h, &cookie, "/api/overview")["workstreams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == ws)
        .unwrap()["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let scope = serde_json::json!({"kind":"project","id":project});
    let raced_attach = || {
        std::fs::remove_file(&alias).unwrap();
        symlink(&doc, &alias).unwrap();
        let entered = root.join("alias.md.classify-entered");
        let release = root.join("alias.md.classify-release");
        let _ = std::fs::remove_file(&entered);
        let _ = std::fs::remove_file(&release);
        std::thread::scope(|threads| {
            let attaching=threads.spawn(||post(&h,&cookie,"/api/artifacts/attach",
                &serde_json::json!({"scope":scope,"reference":{"kind":"file","host":"local","path":alias},"group":"doc","title":"Alias document"}).to_string()));
            wait_until(
                "classification canonicalization after identity resolution",
                || entered.exists(),
            );
            assert_eq!(std::fs::canonicalize(&alias).unwrap(), doc);
            std::fs::remove_file(&alias).unwrap();
            symlink(&map, &alias).unwrap();
            std::fs::write(&release, "classification may now read B").unwrap();
            let (status, reply) = attaching.join().unwrap();
            assert_eq!(
                status, 200,
                "attachment must survive a classification race: {reply}"
            );
            assert_eq!(
                reply["artifact"]["identity"]["path"],
                doc.to_str().unwrap(),
                "identity must have resolved to A before the alias changed"
            );
            reply["artifact"].clone()
        })
    };
    let first = raced_attach();
    let id = first["id"].as_str().unwrap();
    let (status, shared) = post(
        &h,
        &cookie,
        "/api/artifacts/attach",
        &serde_json::json!({"scope":{"kind":"workstream","id":ws},"artifact_id":id}).to_string(),
    );
    assert_eq!(status, 200);
    let attachment = get(&h, &cookie, "/api/artifacts")["artifact_data"]["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["scope"] == scope)
        .unwrap()
        .clone();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!(
                "/api/attachments/{}/detach",
                attachment["id"].as_str().unwrap()
            ),
            &serde_json::json!({"revision":attachment["revision"]}).to_string()
        )
        .0,
        200
    );
    let reattached = raced_attach();
    assert_eq!(reattached["id"], first["id"]);
    let data = get(&h, &cookie, "/api/artifacts")["artifact_data"].clone();
    assert_eq!(data["artifacts"].as_array().unwrap().len(), 1);
    assert_eq!(
        data["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["active"] == true)
            .count(),
        2
    );
    let (status,matching) = post(&h,&cookie,"/api/artifacts/attach",&serde_json::json!({"scope":scope,"reference":{"kind":"file","host":"local","path":map},"group":"doc","title":"Actual map"}).to_string());
    assert_eq!(status, 200);
    assert_eq!(
        matching["artifact"]["classification"]["detected"]["artifact_type"],
        "map"
    );
    assert_eq!(
        matching["artifact"]["classification"]["detected"]["verified"],
        true
    );
    for (stage, artifact) in [
        ("initial owner attach", first),
        ("shared existing-ID attachment", shared["artifact"].clone()),
        ("owner reattach", reattached),
    ] {
        assert_eq!(
            artifact["classification"]["detected"]["artifact_type"], "doc",
            "{stage} used B's map type for document A"
        );
        assert_eq!(
            artifact["classification"]["detected"]["verified"], false,
            "{stage} falsely verified B's evidence for A"
        );
        assert_eq!(
            artifact["classification"]["detected"]["path"],
            doc.to_str().unwrap(),
            "{stage} retained mismatched source evidence"
        );
    }
}

#[test]
fn stalled_artifact_resolution_does_not_block_live_owner_requests() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let doc = root.join("stalled.md");
    std::fs::write(&doc, "fixture").unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let h = start_with(
        &dir.path().join("hub"),
        "demo",
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_FS_STALL_PATH", doc.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    std::thread::scope(|scope| {
        let attaching=scope.spawn(|| post(&h,&cookie,"/api/artifacts/attach",&serde_json::json!({
            "scope":{"kind":"workstream","id":ws},"reference":{"kind":"file","host":"local","path":doc},"title":"Doc"
        }).to_string()));
        wait_until("filesystem stall to begin", || {
            root.join("stalled.md.entered").exists()
        });
        let started = Instant::now();
        get(&h, &cookie, "/api/overview");
        let elapsed = started.elapsed();
        std::fs::write(root.join("stalled.md.release"), "release").unwrap();
        let (status, reply) = attaching.join().unwrap();
        assert_eq!(status, 200, "{reply}");
        assert!(
            elapsed < Duration::from_millis(500),
            "artifact path resolution blocked live requests for {elapsed:?}"
        );
    });
}

fn spoke_sync_fixture(check_agent_state: bool) {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let log = dir.path().join("directory-syncs");
    let spoke = start_spoke(
        &dir.path().join("spoke"),
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_DIR_SYNC_LOG", log.to_str().unwrap()),
        ],
    );
    let call = |request: serde_json::Value| {
        let mut socket = UnixStream::connect(&spoke.socket).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        writeln!(socket, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).unwrap();
        json(&line)
    };
    let request = if check_agent_state {
        let id = call(serde_json::json!({"op":"hello"}))["data"]["spoke_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut store = drover::state::Store::open(dir.path().join("hub.json")).unwrap();
        let project = store.create_project("P").unwrap();
        let ws = store.create_workstream(&project.id, "W").unwrap();
        let mut run = store.create_run(&ws.id, "claude", "/tmp", "demo").unwrap();
        run.spoke_id = Some(id);
        serde_json::json!({"op":"prepare_run", "run":run})
    } else {
        serde_json::json!({"op":"create_tab", "request_id":"sync-check", "workspace":"demo", "cwd":"/tmp", "label":"sync-check"})
    };
    let before = count(&log, "directory sync");
    let reply = call(request);
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(
        count(&log, "directory sync") > before,
        "acknowledged spoke save did not sync the parent directory"
    );
}

#[test]
fn spoke_journal_syncs_its_parent_before_acknowledging() {
    spoke_sync_fixture(false);
}

#[test]
fn spoke_agent_state_syncs_its_parent_before_acknowledging() {
    spoke_sync_fixture(true);
}

#[test]
fn one_github_sync_has_a_deadline_and_retains_watch_diagnostics() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fixture = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            {
                use std::io::BufRead;
                let mut reader = std::io::BufReader::new(&mut stream);
                let mut total = 0;
                loop {
                    let mut line = String::new();
                    let read = reader.read_line(&mut line).unwrap();
                    assert!(read > 0, "fixture request ended before its headers");
                    total += read;
                    assert!(total <= 65536, "fixture request headers too large");
                    if line == "\r\n" {
                        break;
                    }
                }
            }
            stream.set_nonblocking(true).unwrap();
            let until = Instant::now() + Duration::from_secs(14);
            while Instant::now() < until {
                match stream.peek(&mut [0]) {
                    Ok(0) => return,
                    Err(e) if e.kind() != std::io::ErrorKind::WouldBlock => return,
                    _ => {}
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            stream.set_nonblocking(false).unwrap();
            let _=stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]");
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    for repo in ["example/a", "example/b"] {
        store.watch_repository(&p.id, repo, "owner", true).unwrap();
    }
    drop(store);
    let h = start_with(dir.path(), "demo", &[("DROVER_GITHUB_API_BASE", &base)]);
    let cookie = login(&h);
    let start = Instant::now();
    let response = post(&h, &cookie, "/api/github/refresh", "{}");
    let elapsed = start.elapsed();
    fixture.join().unwrap();
    assert_eq!(
        response.0, 400,
        "a sync exceeding its budget must report the deadline"
    );
    assert!(
        elapsed < Duration::from_secs(24),
        "sync monopolized observation for {elapsed:?}"
    );
    for watch in get(&h, &cookie, "/api/artifacts")["artifact_data"]["watches"]
        .as_array()
        .unwrap()
    {
        assert_eq!(watch["health_code"], "timeout");
        assert_eq!(watch["error"], "GitHub did not respond in time");
    }
}

#[test]
fn loopback_github_fixtures_bypass_ambient_proxies() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fixture = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut request = [0; 4096];
                    let _ = stream.read(&mut request).unwrap();
                    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]").unwrap();
                    return true;
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(_) => return false,
            }
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("P").unwrap();
    store
        .watch_repository(&p.id, "example/repo", "owner", true)
        .unwrap();
    drop(store);
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_GITHUB_API_BASE", &base),
            ("HTTP_PROXY", "http://127.0.0.1:9"),
            ("HTTPS_PROXY", "http://127.0.0.1:9"),
            ("ALL_PROXY", "http://127.0.0.1:9"),
            ("http_proxy", "http://127.0.0.1:9"),
            ("https_proxy", "http://127.0.0.1:9"),
            ("all_proxy", "http://127.0.0.1:9"),
            ("NO_PROXY", ""),
            ("no_proxy", ""),
        ],
    );
    let cookie = login(&h);
    assert_eq!(post(&h, &cookie, "/api/github/refresh", "{}").0, 200);
    let watch = get(&h, &cookie, "/api/artifacts")["artifact_data"]["watches"][0].clone();
    let observed = fixture.join().unwrap();
    assert!(
        watch["error"].is_null(),
        "loopback request used ambient proxy: {watch}"
    );
    assert!(observed, "isolated API fixture did not receive the request");
}

/// Synthetic loopback GitHub: serves the raw response currently selected, or
/// drops the connection when it is empty. `{RESET}` becomes a reset at the next second.
fn github_health_fixture() -> (
    String,
    std::sync::Arc<std::sync::Mutex<String>>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mode = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (served, halt) = (mode.clone(), stop.clone());
    std::thread::spawn(move || {
        while !halt.load(std::sync::atomic::Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut request = [0; 4096];
                    let _ = stream.read(&mut request);
                    let reset = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_secs()
                        + 1;
                    let raw = served
                        .lock()
                        .unwrap()
                        .replace("{RESET}", &reset.to_string());
                    if !raw.is_empty() {
                        let _ = stream.write_all(raw.as_bytes());
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    });
    (base, mode, stop)
}

fn github_response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Synthetic proof: typed failure and recovery per state, no credential configured.
#[test]
fn github_watch_health_reports_fixed_codes_and_ledger_transitions_only() {
    let (base, mode, stop) = github_health_fixture();
    let secret = "RAW_BODY_SECRET";
    let body = format!(r#"{{"message":"{secret}"}}"#);
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("P").unwrap();
    drop(store);
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_GITHUB_API_BASE", &base),
            ("DROVER_GITHUB_MIN_REFRESH_MS", "0"),
        ],
    );
    let cookie = login(&h);
    let watch = |h: &Hub, cookie: &str| {
        get(h, cookie, "/api/artifacts")["artifact_data"]["watches"][0].clone()
    };
    // Adding a watch makes the check automatically and shows it on the new card.
    *mode.lock().unwrap() = github_response("404 Not Found", "", &body);
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/projects/{}/github/watches", project.id),
            r#"{"repository":"https://github.com/example/repo","owner_login":"owner","enabled":true}"#
        )
        .0,
        200
    );
    let card = wait_for_health(&h, &cookie, "no_credential");
    assert_eq!(card["credential_configured"], false);
    assert_eq!(
        card["error"],
        "No GitHub credential is configured for this repository owner"
    );
    let states: [(&str, String, &str); 8] = [
        (
            "401",
            github_response("401 Unauthorized", "", &body),
            "no_credential",
        ),
        (
            "403",
            github_response("403 Forbidden", "", &body),
            "no_credential",
        ),
        (
            "rate limit",
            github_response(
                "403 Forbidden",
                "X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: {RESET}\r\n",
                &body,
            ),
            "rate_limited",
        ),
        (
            "429",
            github_response(
                "429 Too Many Requests",
                "X-RateLimit-Reset: {RESET}\r\n",
                &body,
            ),
            "rate_limited",
        ),
        (
            "500",
            github_response("500 Internal Server Error", "", &body),
            "transport",
        ),
        ("dropped", String::new(), "transport"),
        (
            "moved",
            github_response(
                "302 Found",
                "Location: https://elsewhere.example/\r\n",
                &body,
            ),
            "moved",
        ),
        (
            "404",
            github_response("404 Not Found", "", &body),
            "no_credential",
        ),
    ];
    let mut expected = vec!["no_credential".to_string()];
    let mut current = Some("no_credential");
    for (name, raw, code) in states {
        *mode.lock().unwrap() = raw;
        assert_eq!(
            post(&h, &cookie, "/api/github/refresh", "{}").0,
            200,
            "{name}"
        );
        let card = watch(&h, &cookie);
        assert_eq!(card["health_code"], code, "{name}: {card}");
        assert!(!card.to_string().contains(secret), "{name}: {card}");
        // Steady failure writes no further ledger event.
        assert_eq!(post(&h, &cookie, "/api/github/refresh", "{}").0, 200);
        // Recovery clears the health failure on the next refresh.
        std::thread::sleep(Duration::from_millis(2500));
        *mode.lock().unwrap() = github_response("200 OK", "", "[]");
        assert_eq!(post(&h, &cookie, "/api/github/refresh", "{}").0, 200);
        let card = watch(&h, &cookie);
        assert!(card["health_code"].is_null(), "{name} recovery: {card}");
        assert!(card["error"].is_null(), "{name} recovery: {card}");
        if current != Some(code) {
            expected.push(code.to_string());
        }
        expected.push("ok".into());
        current = None;
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let data = get(&h, &cookie, "/api/artifacts");
    assert!(
        data["artifact_data"]["attention"]
            .as_array()
            .unwrap()
            .is_empty(),
        "a persistent failure must stay card-only"
    );
    let ledger = get(&h, &cookie, "/api/ledger");
    let outcomes: Vec<String> = ledger["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "github_watch_health")
        .map(|e| e["outcome"].as_str().unwrap().to_string())
        .collect();
    assert!(!ledger.to_string().contains(secret));
    assert_eq!(
        outcomes, expected,
        "ledger must hold health transitions only: {ledger}"
    );
}

fn counting_github(
    delay_ms: u64,
    status: &'static str,
) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let counted = counted.clone();
            std::thread::spawn(move || {
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = [0; 4096];
                let _ = stream.read(&mut request);
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(delay_ms));
                let _ = stream.write_all(github_response(status, "", "[]").as_bytes());
            });
        }
    });
    (base, hits)
}

fn wait_for_health(h: &Hub, cookie: &str, code: &str) -> serde_json::Value {
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        let card = get(h, cookie, "/api/artifacts")["artifact_data"]["watches"][0].clone();
        if card["health_code"] == code {
            return card;
        }
        assert!(Instant::now() < until, "health never became {code}: {card}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Synthetic proof: a slow GitHub never blocks the add reply, and the result lands later.
#[test]
fn adding_a_watch_never_waits_for_a_slow_github() {
    let (base, _hits) = counting_github(2500, "404 Not Found");
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("P").unwrap();
    drop(store);
    let h = start_with(dir.path(), "demo", &[("DROVER_GITHUB_API_BASE", &base)]);
    let cookie = login(&h);
    let started = Instant::now();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/projects/{}/github/watches", project.id),
            r#"{"repository":"example/repo","owner_login":"owner","enabled":true}"#
        )
        .0,
        200
    );
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "add waited for GitHub: {:?}",
        started.elapsed()
    );
    wait_for_health(&h, &cookie, "no_credential");
}

/// Synthetic proof: repeated adds are throttled per repository, and a manual refresh
/// pressed too quickly on a failing watch returns the current state without another request.
#[test]
fn repeat_adds_and_quick_refreshes_do_not_hammer_github() {
    let (base, hits) = counting_github(0, "404 Not Found");
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("P").unwrap();
    drop(store);
    let h = start_with(dir.path(), "demo", &[("DROVER_GITHUB_API_BASE", &base)]);
    let cookie = login(&h);
    let path = format!("/api/projects/{}/github/watches", project.id);
    let add = r#"{"repository":"example/repo","owner_login":"owner","enabled":true}"#;
    let remove = r#"{"repository":"example/repo","owner_login":"owner","enabled":false}"#;
    for _ in 0..3 {
        assert_eq!(post(&h, &cookie, &path, add).0, 200);
        assert_eq!(post(&h, &cookie, &path, remove).0, 200);
    }
    assert_eq!(post(&h, &cookie, &path, add).0, 200);
    // The request is made in the background; a loaded runner can take well over a second.
    let waited = Instant::now();
    while hits.load(std::sync::atomic::Ordering::SeqCst) == 0
        && waited.elapsed() < Duration::from_secs(15)
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "an add loop must make one request"
    );
    for _ in 0..4 {
        assert_eq!(post(&h, &cookie, "/api/github/refresh", "{}").0, 200);
    }
    // One refresh lists pulls once; the rest return current state.
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[test]
fn github_configuration_failures_are_visible_on_every_watch() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens.json");
    std::fs::write(&tokens, r#"{"example":"PRIVATE_TOKEN_MUST_NOT_APPEAR"}"#).unwrap();
    std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(0o644)).unwrap();
    let state = dir.path().join("hub");
    std::fs::create_dir(&state).unwrap();
    let mut store = open_store(&state);
    let p = store.create_project("P").unwrap();
    for repo in ["example/a", "example/b"] {
        store.watch_repository(&p.id, repo, "owner", true).unwrap();
    }
    drop(store);
    let h = start_with(
        &state,
        "demo",
        &[("DROVER_GITHUB_TOKENS_FILE", tokens.to_str().unwrap())],
    );
    let cookie = login(&h);
    assert_eq!(post(&h, &cookie, "/api/github/refresh", "{}").0, 400);
    let data = get(&h, &cookie, "/api/artifacts");
    for watch in data["artifact_data"]["watches"].as_array().unwrap() {
        let error = watch["error"]
            .as_str()
            .expect("watch hid the configuration failure");
        assert_eq!(watch["health_code"], "config_error");
        assert_eq!(error, "GitHub credential configuration is invalid");
        assert!(!error.contains("PRIVATE_TOKEN"));
        assert!(watch["last_sync_ms"].is_u64());
    }
}

#[test]
fn state_and_ledger_sync_parent_directories() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let log = dir.path().join("directory-syncs");
    let state = dir.path().join("hub");
    let h = start_with(
        &state,
        "demo",
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_DIR_SYNC_LOG", log.to_str().unwrap()),
        ],
    );
    let c = login(&h);
    workstream(&h, &c);
    let before = count(&log, "directory sync");
    assert!(
        before >= 3,
        "state saves and first ledger creation must sync their parent; got {before}"
    );
    let id = get(&h, &c, "/api/ledger")["events"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        post(&h, &c, &format!("/api/ledger/{id}/delete"), "{}").0,
        200
    );
    assert!(
        count(&log, "directory sync") > before,
        "the ledger tombstone append must sync its parent"
    );
}

#[test]
fn unrelated_saves_never_touch_the_ledger_after_a_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("P").unwrap();
    let event = store.ledger_events().unwrap().remove(0);
    store.delete_ledger_event(&event.id).unwrap();
    let ledger = std::fs::read(ledger_file(dir.path())).unwrap();
    store
        .configure_project(&project.id, None, Default::default())
        .unwrap();
    assert_eq!(std::fs::read(ledger_file(dir.path())).unwrap(), ledger);
}

#[test]
fn malformed_ledger_count_is_exposed_to_api_and_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("hub");
    let hub = start(&state, "demo");
    let cookie = login(&hub);
    let ledger = ledger_file(&state);
    std::fs::write(&ledger, b"broken record\n").unwrap();
    assert_eq!(get(&hub, &cookie, "/api/ledger")["skipped_records"], 1);
    let recovered = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["recover", "--ledger"])
        .arg(&ledger)
        .output()
        .unwrap();
    assert!(recovered.status.success());
    assert_eq!(
        json(std::str::from_utf8(&recovered.stdout).unwrap())["skipped_records"],
        1
    );
    assert_eq!(std::fs::read(&ledger).unwrap(), b"broken record\n");
}

#[test]
fn a_deletion_survives_losing_state_json_and_recover_honours_it() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("hub");
    let mut h = start(&state, "demo");
    let c = login(&h);
    assert_eq!(
        post(&h, &c, "/api/projects", r#"{"name":"Hidden project"}"#).0,
        200
    );
    let id = get(&h, &c, "/api/ledger")["events"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, reply) = post(&h, &c, &format!("/api/ledger/{id}/delete"), "{}");
    assert_eq!(status, 200, "{reply}");
    assert!(reply.get("purge_pending").is_none(), "{reply}");
    assert!(get(&h, &c, "/api/ledger")["events"]
        .as_array()
        .unwrap()
        .is_empty());
    // Delete hides; the ledger keeps the text and only grows.
    let ledger = std::fs::read_to_string(ledger_file(&state)).unwrap();
    assert!(ledger.contains("Hidden project"), "{ledger}");
    assert!(
        ledger.contains(&format!("\"deleted\":\"{id}\"")),
        "{ledger}"
    );
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    std::fs::remove_file(state_file(&state)).unwrap();
    h = start(&state, "demo");
    let c = login(&h);
    assert!(get(&h, &c, "/api/ledger")["events"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(get(&h, &c, "/api/ledger")["skipped_records"], 0);
    let recovered = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["recover", "--ledger"])
        .arg(ledger_file(&state))
        .output()
        .unwrap();
    assert!(recovered.status.success());
    assert!(!String::from_utf8_lossy(&recovered.stdout).contains("Hidden project"));
}

#[test]
fn adopting_an_unknown_local_launch_recovers_its_live_pane() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("hub");
    std::fs::create_dir(&state).unwrap();
    let mut store = open_store(&state);
    let p = store.create_project("P").unwrap();
    let w = store.create_workstream(&p.id, "W").unwrap();
    let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    store
        .update_run(&run.id, |r| {
            r.status = drover::state::RunStatus::Unknown;
            r.pane_id = Some("w1:p9".into());
            r.terminal_id = Some("term_new".into());
        })
        .unwrap();
    drop(store);
    let panes = dir.path().join("panes");
    write_pane_snapshot(&panes, r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","agent":"claude","agent_session":"live","agent_status":"working"}]}"#).unwrap();
    let h = start_with(
        &state,
        "demo",
        &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
    );
    let c = login(&h);
    let (status, reply) = post(
        &h,
        &c,
        &format!("/api/workstreams/{}/adopt", w.id),
        r#"{"pane_id":"w1:p9"}"#,
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["run"]["status"], "running");
    assert_eq!(
        run_view(&h, &c, reply["run"]["id"].as_str().unwrap())["verification"]["state"],
        "verified"
    );
}

#[test]
fn adopting_a_pane_mid_launch_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes.json");
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_START_DELAY", "4"),
        ],
    );
    let c = login(&h);
    let w = workstream(&h, &c);
    let (status, run) = post(
        &h,
        &c,
        &format!("/api/workstreams/{w}/runs"),
        r#"{"cwd":"/tmp"}"#,
    );
    assert_eq!(status, 200);
    let id = run["run"]["id"].as_str().unwrap();
    wait_until("agent start in flight", || count(&log, "agent start") == 1);
    assert_eq!(run_view(&h, &c, id)["status"], "launching");
    write_pane_snapshot(&panes, r#"{"panes":[{"pane_id":"w1:p9","terminal_id":"term_new","workspace_id":"w1","agent":"claude","agent_session":"launch-conversation","agent_status":"working","focused":false}]}"#).unwrap();
    let (status, reply) = post(
        &h,
        &c,
        &format!("/api/workstreams/{w}/adopt"),
        r#"{"pane_id":"w1:p9"}"#,
    );
    assert_eq!(status, 400, "{reply}");
    assert!(reply["error"].as_str().unwrap().contains("already tracked"));
    assert_eq!(
        get(&h, &c, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_real_directory_sync_failure_keeps_the_priority_change_and_reports_unconfirmed_durability() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let armed = dir.path().join("directory-fault");
    let state = dir.path().join("hub");
    let env = [
        (
            if cfg!(target_os = "macos") {
                "DYLD_INSERT_LIBRARIES"
            } else {
                "LD_PRELOAD"
            },
            shim.to_str().unwrap(),
        ),
        ("TEST_FAIL_DIR_SYNC", armed.to_str().unwrap()),
    ];
    let mut h = start_with(&state, "demo", &env);
    let c = login(&h);
    let w = workstream(&h, &c);
    std::fs::write(&armed, "fail directory syncs").unwrap();
    let (status, reply) = post(
        &h,
        &c,
        &format!("/api/workstreams/{w}/priority"),
        r#"{"priority":"now"}"#,
    );
    assert_eq!(
        status, 200,
        "the rename landed, so the change is kept: {reply}"
    );
    let overview = get(&h, &c, "/api/overview");
    assert_eq!(overview["workstreams"][0]["priority"], "now");
    assert!(
        overview["ledger_error"]
            .as_str()
            .unwrap()
            .contains("Durability not confirmed"),
        "{overview}"
    );
    std::fs::remove_file(&armed).unwrap();
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    h = start_with(&state, "demo", &env);
    let c = login(&h);
    assert_eq!(
        get(&h, &c, "/api/overview")["workstreams"][0]["priority"],
        "now",
        "the landed change survives a restart"
    );
    let (status, _) = post(
        &h,
        &c,
        &format!("/api/workstreams/{w}/priority"),
        r#"{"priority":"next"}"#,
    );
    assert_eq!(status, 200);
    let overview = get(&h, &c, "/api/overview");
    assert_eq!(overview["workstreams"][0]["priority"], "next");
    assert!(
        !overview["ledger_error"]
            .as_str()
            .unwrap_or("")
            .contains("Durability not confirmed"),
        "{overview}"
    );
}

#[test]
fn run_summary_pages_exclude_launch_payloads_and_details_are_on_demand() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("Summaries").unwrap();
    let w = store
        .create_workstream(&p.id, "All history retained")
        .unwrap();
    let text = "PRIVATE_LAUNCH_CONTENT".repeat(1000);
    let settings = drover::workflow::EffectiveLaunch {
        agent_kind: drover::state::AgentKind::None,
        workstream_id: w.id.clone(),
        workflow_id: "wf".into(),
        workflow_revision: 1,
        workflow_name: "Frozen".into(),
        host: "local".into(),
        cwd: "/tmp".into(),
        cli: "claude".into(),
        model: None,
        instructions: text.clone(),
        prompt: text.clone(),
        final_prompt: text.clone(),
    };
    let run = store
        .create_run_with_launch(&w.id, "claude", "/tmp", "demo", Some(settings.clone()))
        .unwrap();
    store
        .update_run(&run.id, |r| {
            r.status = drover::state::RunStatus::Failed;
            r.completed_ms = Some(41);
            r.archived_ms = Some(42);
            r.source_preview = Some(drover::planning::SourcePreview {
                request: drover::planning::SourceRequest::Document {
                    attachment_id: "attachment".into(),
                },
                options: Default::default(),
                source: drover::planning::RunSource::Document {
                    artifact_id: "artifact".into(),
                    attachment_id: "attachment".into(),
                    attachment_revision: 1,
                    reference: drover::planning::DocumentReference::File {
                        host: "local".into(),
                        path: "/tmp/doc.md".into(),
                    },
                },
                settings,
                execution_spoke_id: None,
                execution_session: Some("demo".into()),
            });
        })
        .unwrap();
    drop(store);
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let host = format!("127.0.0.1:{}", h.port);
    let (status, _, body) = req(
        h.port,
        "GET",
        "/api/run-summaries/v1?limit=1",
        &host,
        Some(&cookie),
        None,
    );
    assert_eq!(status, 200, "versioned compact summaries must be available");
    assert!(
        body.len() < 6000,
        "one compact row grew with launch instructions: {} bytes",
        body.len()
    );
    assert!(!body.contains("PRIVATE_LAUNCH_CONTENT"));
    let page = json(&body);
    assert_eq!(page["version"], 1);
    assert_eq!(page["total"], 1);
    assert_eq!(page["runs"][0]["id"], run.id);
    assert_eq!(page["runs"][0]["completed_ms"], 41);
    assert_eq!(page["runs"][0]["archived_ms"], 42);
    assert_eq!(page["runs"][0]["herdr_target"]["session"], "demo");
    assert!(page["runs"][0].get("launch").is_none());
    assert!(page["runs"][0].get("source_preview").is_none());
    assert!(page["runs"][0].get("verification").is_some());
    assert_eq!(
        page["runs"][0]["source"],
        serde_json::json!({"kind":"document","artifact_id":"artifact","attachment_id":"attachment"}),
        "summaries need navigation IDs, not full source paths or credentials"
    );
    let detail = get(&h, &cookie, &format!("/api/runs/{}/detail/v1", run.id));
    assert_eq!(detail["run"]["id"], run.id);
    assert_eq!(detail["run"]["launch"]["final_prompt"], text);
    assert_eq!(
        detail["run"]["source_preview"]["settings"]["final_prompt"],
        text
    );
}

#[test]
fn run_observations_belong_to_native_detail_snapshots_not_cursor_request_clocks() {
    let dir = tempfile::tempdir().unwrap();
    let panes = dir.path().join("panes.json");
    std::fs::write(&panes, snapshot("term_a", "sess-1", "claude")).unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("Observation snapshots").unwrap();
    let workstream = store
        .create_workstream(&project.id, "Cursor observations")
        .unwrap();
    let unknown = store
        .create_run(&workstream.id, "claude", "/tmp", "demo")
        .unwrap();
    store
        .update_run(&unknown.id, |run| run.created_ms = 30)
        .unwrap();
    let active = store
        .create_run(&workstream.id, "claude", "/tmp", "demo")
        .unwrap();
    store
        .update_run(&active.id, |run| {
            run.created_ms = 20;
            run.status = drover::state::RunStatus::Running;
            run.pane_id = Some("w1:p1".into());
            run.terminal_id = Some("term_a".into());
            run.agent_session = Some("sess-1".into());
            run.herdr_target = Some(drover::herdr::HerdrTarget::tui("demo"));
        })
        .unwrap();
    let older = store
        .create_run(&workstream.id, "claude", "/tmp", "demo")
        .unwrap();
    store
        .update_run(&older.id, |run| run.created_ms = 10)
        .unwrap();
    drop(store);
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
    );
    let cookie = login(&h);
    let first = get(&h, &cookie, "/api/run-summaries/v1?limit=1");
    let cursor = first["next_cursor"].as_str().unwrap();
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("cursor", cursor)
        .append_pair("limit", "1")
        .finish();
    let path = format!("/api/run-summaries/v1?{query}");
    let page = get(&h, &cookie, &path);
    assert_eq!(page["runs"][0]["id"], active.id);
    std::thread::sleep(Duration::from_millis(10));
    assert_eq!(
        page["runs"],
        get(&h, &cookie, &path)["runs"],
        "a live pane must not inject a request clock into fixed-cursor records"
    );
    assert!(
        page["runs"][0].get("observation_ms").is_none(),
        "volatile native detail observations do not belong in compact cursor records"
    );
    let unknown = run_view(&h, &cookie, &unknown.id);
    assert_eq!(unknown["status"], "unknown");
    assert!(
        unknown["observation_ms"].is_null(),
        "a successful host read cannot invent an observation of an unknown no-pane run"
    );
    let first = run_view(&h, &cookie, &active.id);
    assert_eq!(first["verification"]["state"], "verified");
    let first_time = first["observation_ms"]
        .as_u64()
        .expect("verified native detail has an observation time");
    std::thread::sleep(Duration::from_millis(10));
    let second = run_view(&h, &cookie, &active.id);
    assert!(
        second["observation_ms"].as_u64().unwrap() > first_time,
        "a genuinely new native detail snapshot must advance its observation time"
    );
    std::fs::write(
        &panes,
        snapshot("replacement_terminal", "replacement_session", "claude"),
    )
    .unwrap();
    let reused = run_view(&h, &cookie, &active.id);
    assert_ne!(reused["verification"]["state"], "verified");
    assert!(
        reused["observation_ms"].is_null(),
        "a replacement occupant is not a new verified observation of this run"
    );
}

#[test]
fn run_summary_cursor_keeps_membership_and_order_while_runs_are_added_and_renamed() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("Pages").unwrap();
    let w = store.create_workstream(&p.id, "Complete history").unwrap();
    let mut expected = Vec::new();
    for time in [10, 10, 11, 12, 13] {
        let r = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        store.update_run(&r.id, |r| r.created_ms = time).unwrap();
        expected.push((time, r.id));
    }
    expected.sort_by(|a, b| b.cmp(a));
    let expected: Vec<_> = expected.into_iter().map(|(_, id)| id).collect();
    drop(store);
    let mut h = start(dir.path(), "demo");
    let cookie = login(&h);
    let first = get(&h, &cookie, "/api/run-summaries/v1?limit=2");
    assert_eq!(first["total"], 5);
    let cursor = first["next_cursor"]
        .as_str()
        .expect("a bounded first page must expose continuation");
    let new = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{}/runs", w.id),
        &serde_json::json!({"cwd":"/tmp","cli":"claude"}).to_string(),
    )
    .1;
    assert_eq!(new["ok"], true);
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!("/api/runs/{}/name", expected[3]),
            r#"{"agent_kind":"review","custom_name":"Changed between pages"}"#
        )
        .0,
        200
    );
    let mut reporter = McpClient::from_command(
        env!("CARGO_BIN_EXE_drover"),
        &[
            "mcp".into(),
            "--socket".into(),
            hub_socket(dir.path()).to_string_lossy().into_owned(),
            "--run".into(),
            expected[3].clone(),
        ],
    );
    assert!(
        !reporter
            .tool(
                "drover_report_status",
                serde_json::json!({"message":"Working between pages"})
            )
            .0
    );
    drop(reporter);
    h.child.kill().unwrap();
    h.child.wait().unwrap();
    drop(h);
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let mut actual: Vec<String> = first["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().into())
        .collect();
    let mut next = Some(cursor.to_owned());
    while let Some(cursor) = next {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("cursor", &cursor)
            .append_pair("limit", "2")
            .finish();
        let page = get(&h, &cookie, &format!("/api/run-summaries/v1?{query}"));
        assert_eq!(page["total"], 5);
        assert_eq!(
            page["runs"],
            get(&h, &cookie, &format!("/api/run-summaries/v1?{query}"))["runs"],
            "cursor retry duplicated or skipped records"
        );
        actual.extend(
            page["runs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_str().unwrap().to_owned()),
        );
        next = page["next_cursor"].as_str().map(str::to_owned);
    }
    assert_eq!(actual, expected);
    assert_eq!(
        get(
            &h,
            &cookie,
            &format!("/api/runs/{}/summary/v1", expected[3])
        )["run"]["reported_status"],
        "Working between pages"
    );
    let host = format!("127.0.0.1:{}", h.port);
    for path in [
        "/api/run-summaries/v1?limit=0",
        "/api/run-summaries/v1?limit=201",
        "/api/run-summaries/v1?cursor=invalid",
    ] {
        assert_eq!(req(h.port, "GET", path, &host, Some(&cookie), None).0, 400);
    }
    let changed = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("cursor", cursor)
        .append_pair("host", "another-host")
        .finish();
    assert_eq!(
        req(
            h.port,
            "GET",
            &format!("/api/run-summaries/v1?{changed}"),
            &host,
            Some(&cookie),
            None
        )
        .0,
        400,
        "a cursor cannot silently change filters"
    );
    assert_eq!(
        req(h.port, "GET", "/api/runs", &host, Some(&cookie), None).0,
        404,
        "retired full list must not silently change shape"
    );

    assert_eq!(
        get(&h, &cookie, "/api/run-summaries/v1?limit=2")["total"],
        6
    );
}

#[test]
fn run_summary_attention_includes_old_uncertain_runs_outside_the_recent_page() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("Queue").unwrap();
    let w = store.create_workstream(&p.id, "Old attention").unwrap();
    let old = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    store
        .update_run(&old.id, |r| {
            r.status = drover::state::RunStatus::Unknown;
            r.launch_prompt_outcome = Some(drover::state::InputOutcome::DeliveryUnknown);
        })
        .unwrap();
    for _ in 0..55 {
        store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    }
    drop(store);
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let recent = get(&h, &cookie, "/api/run-summaries/v1?limit=2");
    assert!(recent["runs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["id"] != old.id));
    let attention = get(&h, &cookie, "/api/run-summaries/v1?attention=true&limit=2");
    assert_eq!(attention["runs"].as_array().unwrap().len(), 1);
    assert_eq!(attention["runs"][0]["id"], old.id);
    assert_eq!(
        attention["runs"][0]["launch_prompt_outcome"],
        "delivery_unknown"
    );
}

#[test]
fn run_summary_workstream_page_can_open_old_history_without_paging_other_workstreams() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("Scopes").unwrap();
    let old_ws = store.create_workstream(&p.id, "Old").unwrap();
    let recent_ws = store.create_workstream(&p.id, "Recent").unwrap();
    let old = store
        .create_run(&old_ws.id, "claude", "/tmp", "demo")
        .unwrap();
    for _ in 0..55 {
        store
            .create_run(&recent_ws.id, "claude", "/tmp", "demo")
            .unwrap();
    }
    drop(store);
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let page = get(
        &h,
        &cookie,
        &format!("/api/run-summaries/v1?workstream_id={}&limit=2", old_ws.id),
    );
    assert_eq!(page["total"], 1);
    assert_eq!(page["runs"][0]["id"], old.id);
    assert!(page["next_cursor"].is_null());
}

#[test]
fn run_summary_search_finds_readable_names_beyond_the_recent_page() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("Search").unwrap();
    let w = store.create_workstream(&p.id, "History").unwrap();
    let old = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    store
        .name_run(&old.id, drover::state::AgentKind::Review, Some("Old audit"))
        .unwrap();
    for _ in 0..55 {
        store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    }
    drop(store);
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let page = get(
        &h,
        &cookie,
        "/api/run-summaries/v1?search=old%20AUDIT&limit=2",
    );
    assert_eq!(page["total"], 1);
    assert_eq!(page["runs"][0]["id"], old.id);
}

#[test]
fn search_cursor_rejects_a_rename_that_changes_membership() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let project = store.create_project("Project").unwrap();
    let ws = store.create_workstream(&project.id, "Runs").unwrap();
    let mut ids = Vec::new();
    for created_ms in [1, 2] {
        let run = store.create_run(&ws.id, "claude", "/tmp", "demo").unwrap();
        store
            .update_run(&run.id, |run| run.created_ms = created_ms)
            .unwrap();
        store
            .name_run(
                &run.id,
                drover::state::AgentKind::None,
                Some("Matching name"),
            )
            .unwrap();
        ids.push(run.id);
    }
    drop(store);
    let hub = start(dir.path(), "demo");
    let cookie = login(&hub);
    let route = "/api/run-summaries/v1?search=Matching&limit=1";
    let first = get(&hub, &cookie, route);
    assert_eq!(first["runs"][0]["id"], ids[1]);
    let cursor = first["next_cursor"].as_str().unwrap();
    let (status, body) = post(
        &hub,
        &cookie,
        &format!("/api/runs/{}/name", ids[0]),
        r#"{"agent_kind":"none","custom_name":"Renamed"}"#,
    );
    assert_eq!(status, 200, "{body}");
    let encoded = url::form_urlencoded::byte_serialize(cursor.as_bytes()).collect::<String>();
    let (status, _, body) = req(
        hub.port,
        "GET",
        &format!("{route}&cursor={encoded}"),
        "localhost",
        Some(&cookie),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("cursor"), "{body}");
}

#[test]
fn run_summary_attention_keeps_old_local_outage_runs_and_excludes_other_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open_store(dir.path());
    let p = store.create_project("Outage").unwrap();
    let w = store
        .create_workstream(&p.id, "Retained affected runs")
        .unwrap();
    let old = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
    store
        .update_run(&old.id, |r| {
            r.created_ms = 1;
            r.status = drover::state::RunStatus::Running;
        })
        .unwrap();
    for archived in [false, true] {
        let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        store
            .update_run(&run.id, |r| {
                r.status = drover::state::RunStatus::Running;
                r.archived_ms = archived.then_some(3);
                r.completed_ms = (!archived).then_some(3);
            })
            .unwrap();
    }
    let foreign = store
        .create_run(&w.id, "claude", "/tmp", "other-session")
        .unwrap();
    store
        .update_run(&foreign.id, |r| {
            r.created_ms = 2;
            r.status = drover::state::RunStatus::Running;
        })
        .unwrap();
    for i in 0..55 {
        let run = store.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        store
            .update_run(&run.id, |r| {
                r.created_ms = 10 + i;
                r.status = drover::state::RunStatus::Failed;
            })
            .unwrap();
    }
    drop(store);
    let outage = dir.path().join("outage");
    std::fs::write(&outage, "offline").unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_OUTAGE", outage.to_str().unwrap())],
    );
    let cookie = login(&h);
    let panes = get(&h, &cookie, "/api/panes");
    assert_eq!(panes["affected_run_ids"], serde_json::json!([old.id]));
    let hosts = get(&h, &cookie, "/api/hosts");
    assert_eq!(hosts["hosts"][0]["affected_runs"], 1, "{hosts}");
    let recent = get(&h, &cookie, "/api/run-summaries/v1?limit=2");
    assert!(recent["runs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["id"] != old.id));
    let attention = get(&h, &cookie, "/api/run-summaries/v1?attention=true&limit=2");
    assert_eq!(attention["runs"].as_array().unwrap().len(), 1);
    assert_eq!(attention["runs"][0]["id"], old.id);
}

#[test]
fn relay_exits_when_spoke_closes_with_stdin_still_open() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("relay.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut relay = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["relay", "--socket"])
            .arg(&socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    let peer = loop {
        match listener.accept() {
            Ok((peer, _)) => break peer,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("relay accept failed: {error}"),
        }
        assert!(
            relay.try_wait().unwrap().is_none(),
            "relay exited before connecting"
        );
        assert!(Instant::now() < deadline, "relay did not connect");
        std::thread::sleep(Duration::from_millis(10));
    };
    // Let tokio start its blocking stdin read, then close only the spoke end.
    std::thread::sleep(Duration::from_millis(200));
    drop(peer);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(status) = relay.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "relay stayed alive after spoke EOF"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_stalled_spoke_directory_probe_does_not_block_hello() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mount");
    std::fs::create_dir(&path).unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let spoke = start_spoke(
        &dir.path().join("spoke"),
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_FS_STALL_PATH", path.to_str().unwrap()),
            ("TOKIO_WORKER_THREADS", "1"),
        ],
    );
    let mut probe = std::os::unix::net::UnixStream::connect(&spoke.socket).unwrap();
    writeln!(
        probe,
        "{}",
        serde_json::json!({"op":"check_directory","path":path})
    )
    .unwrap();
    wait_until("directory probe entered", || {
        path.with_extension("entered").exists()
    });
    let mut hello = std::os::unix::net::UnixStream::connect(&spoke.socket).unwrap();
    writeln!(hello, "{{\"op\":\"hello\"}}").unwrap();
    let result = read_line_with_timeout(
        &mut std::io::BufReader::new(hello),
        Duration::from_millis(500),
    );
    std::fs::write(path.with_extension("release"), "go").unwrap();
    assert!(json(&result.expect("filesystem probe blocked Hello"))["ok"]
        .as_bool()
        .unwrap());
}

fn spoke_rpc(spoke: &Spoke, request: serde_json::Value) -> serde_json::Value {
    let mut socket = std::os::unix::net::UnixStream::connect(&spoke.socket).unwrap();
    writeln!(socket, "{request}").unwrap();
    let line = read_line_with_timeout(
        &mut std::io::BufReader::new(socket),
        Duration::from_secs(10),
    )
    .unwrap();
    json(&line)
}

#[test]
fn a_real_directory_sync_failure_refuses_the_spoke_request_and_a_retry_gets_the_same_answer() {
    let dir = tempfile::tempdir().unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let armed = dir.path().join("armed");
    let spoke = start_spoke(
        &dir.path().join("spoke"),
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_FAIL_DIR_SYNC", armed.to_str().unwrap()),
        ],
    );
    std::fs::write(&armed, "fail").unwrap();
    let request = serde_json::json!({"op":"create_tab","request_id":"committed","workspace":"demo","cwd":"/tmp","label":"committed"});
    let refused = spoke_rpc(&spoke, request.clone());
    std::fs::remove_file(&armed).unwrap();
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("the request was not run"),
        "{refused}"
    );
    // The operation did not run, so the entry is settled in memory as that
    // reply: every retry gets the same answer and is never run.
    for _ in 0..2 {
        let reply = spoke_rpc(&spoke, request.clone());
        assert_eq!(reply, refused, "{reply}");
    }
    // Disk still holds the in-flight entry until the next save, so a restart
    // before then would answer ambiguous.
    let disk = json(&std::fs::read_to_string(dir.path().join("spoke/journal.json")).unwrap());
    assert!(disk["committed"]["reply"].is_null(), "{disk}");
}

#[test]
fn spoke_refuses_to_advertise_identity_without_file_sync() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("spoke");
    let shim = filesystem_fault_shim(dir.path());
    let mut child = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_drover"))
            .args(["spoke", "--state-dir"])
            .arg(&state)
            .args(["--herdr-bin", FAKE_HERDR, "--herdr-session", "demo"])
            .env(
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim,
            )
            .env("TEST_FAIL_FILE_SYNC_PATH", state.join("spoke-id.tmp"))
            .env("TEST_HOLD_FILE_SYNC_FAILURE", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    wait_until("spoke identity file sync reached", || {
        state.join("spoke-id.tmp.entered").exists()
    });
    let socket = std::os::unix::net::UnixStream::connect(state.join("spoke.sock"));
    std::fs::write(state.join("spoke-id.tmp.release"), "").unwrap();
    let mut socket = socket.unwrap();
    let hello = writeln!(socket, "{{\"op\":\"hello\"}}").and_then(|_| {
        read_line_with_timeout(&mut std::io::BufReader::new(socket), Duration::from_secs(2))
    });
    match hello {
        Ok(line) => assert!(!json(&line)["data"]["spoke_id"].is_string(), "{line}"),
        Err(error) => assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::BrokenPipe
            ),
            "{error}"
        ),
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(!status.success());
            break;
        }
        // The listener is bound before Spoke::open; its pathname alone does
        // not advertise an identity. Startup must fail before serving Hello.
        assert!(
            Instant::now() < deadline,
            "spoke did not fail the identity save"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!state.join("spoke-id").exists());
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        stderr.contains("syncing spoke identity") && stderr.contains("spoke-id.tmp"),
        "{stderr}"
    );
}

#[test]
fn remote_reconciliation_preserves_the_specific_start_failure() {
    let r = remote(&[("FAKE_HERDR_NOT_READY", "1")]);
    wait_host(&r.hub, &r.cookie, "remote connected", |h| {
        h["state"] == "connected"
    });
    let ws = workstream(&r.hub, &r.cookie);
    let (_, reply) = remote_launch(&r.hub, &r.cookie, &ws, "/tmp");
    let id = reply["run"]["id"].as_str().unwrap();
    wait_until("unknown start", || {
        run_view(&r.hub, &r.cookie, id)["status"] == "unknown"
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let run = run_view(&r.hub, &r.cookie, id);
        assert!(
            run["detail"].as_str().unwrap().contains("agent is blocked"),
            "start diagnosis lost: {run}"
        );
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn spoke_socket_is_private_at_bind_and_state_directory_is_private() {
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
    let shim = filesystem_fault_shim(dir.path());
    for role in ["spoke", "hub"] {
        let state = dir.path().join(role);
        let socket = shared.join(format!("{role}.sock"));
        let log = dir.path().join(format!("{role}.bind-modes"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_drover"));
        command
            .args([role, "--state-dir"])
            .arg(&state)
            .arg("--socket")
            .arg(&socket)
            .args(["--herdr-bin", FAKE_HERDR, "--herdr-session", "demo"])
            .env(
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                &shim,
            )
            .env("TEST_SOCKET_BIND_MODE_LOG", &log)
            .stdout(Stdio::null());
        if role == "hub" {
            command.args(["--listen", "127.0.0.1:0"]);
        }
        // SAFETY: only the child changes its umask before exec.
        unsafe {
            command.pre_exec(|| {
                libc::umask(0);
                Ok(())
            });
        }
        let mut child = ChildGuard(command.spawn().unwrap());
        wait_until("private socket publication", || {
            assert!(
                child.try_wait().unwrap().is_none(),
                "{role} exited during startup"
            );
            socket.exists()
        });
        let modes = std::fs::read_to_string(log).unwrap();
        assert!(!modes.is_empty());
        for line in modes.lines() {
            let modes: Vec<_> = line
                .split_whitespace()
                .map(|v| u32::from_str_radix(v, 8).unwrap())
                .collect();
            assert!(
                modes[0] & 0o077 == 0 || modes[1] & 0o077 == 0,
                "{role} socket exposed during bind: {line}"
            );
        }
        assert_eq!(
            std::fs::metadata(socket).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(state).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}

#[cfg(test)]
mod settings_targets {
    use super::*;
    use drover::herdr::{HerdrBackend, HerdrTarget};

    fn fixture(dir: &std::path::Path, legacy_core: bool) -> (String, String, serde_json::Value) {
        let path = state_file(dir);
        let mut store = drover::state::Store::open(&path).unwrap();
        let project = store.create_project("Recorded project").unwrap();
        let workstream = store
            .create_workstream(&project.id, "Historical run")
            .unwrap();
        let run = store
            .create_run(&workstream.id, "codex", "/tmp", "historical")
            .unwrap();
        store
            .update_run(&run.id, |r| r.status = drover::state::RunStatus::Failed)
            .unwrap();
        let mut data = store.data.clone();
        drop(store);
        if legacy_core {
            data.local_herdr_target = Some(HerdrTarget {
                backend: HerdrBackend::Core,
                session: "legacy-core".into(),
                socket: None,
                machine: None,
            });
            std::fs::write(&path, serde_json::to_vec_pretty(&data).unwrap()).unwrap();
        }
        (
            workstream.id,
            run.id,
            serde_json::to_value(run.herdr_target).unwrap(),
        )
    }
    fn save(
        h: &Hub,
        cookie: &str,
        change: impl FnOnce(&mut serde_json::Value),
    ) -> serde_json::Value {
        let view = get(h, cookie, "/api/settings")["settings"].clone();
        let mut config = view["stored"].clone();
        change(&mut config);
        let (status, result) = post(
            h,
            cookie,
            "/api/settings",
            &serde_json::json!({"revision":view["revision"],"config":config}).to_string(),
        );
        assert_eq!(status, 200, "{result}");
        result["settings"].clone()
    }
    fn automatic(view: &serde_json::Value) {
        assert!(view["stored"]["local_target"].is_null());
        assert_eq!(view["stored"]["local_target_selected"], true);
        assert_eq!(view["resolved_targets"]["local"]["backend"], "tui");
        assert_eq!(view["resolved_targets"]["local"]["session"], "demo");
    }
    #[test]
    fn clearing_a_local_core_selector_survives_restart_after_an_intervening_state_write() {
        let dir = tempfile::tempdir().unwrap();
        let (workstream, run, pin) = fixture(dir.path(), false);
        let h = start_bin(dir.path(), "demo", "/usr/bin/false", &[]);
        let cookie = login(&h);
        let core = save(
            &h,
            &cookie,
            |c| c["local_target"] = serde_json::json!({"backend":"core","session":"unsupported","socket":null,"machine":null}),
        );
        assert_eq!(core["resolved_targets"]["local"]["backend"], "core");
        assert_eq!(
            post(
                &h,
                &cookie,
                "/api/projects",
                r#"{"name":"Force durable Core state"}"#
            )
            .0,
            200
        );
        let durable: serde_json::Value =
            serde_json::from_slice(&std::fs::read(state_file(dir.path())).unwrap()).unwrap();
        assert_eq!(durable["local_herdr_target"]["backend"], "core");
        automatic(&save(&h, &cookie, |c| {
            c["local_target"] = serde_json::Value::Null;
            c.as_object_mut().unwrap().remove("local_target_selected");
        }));
        assert_eq!(run_view(&h, &cookie, &run)["herdr_target"], pin);
        drop(h);
        let h = start_bin(dir.path(), "demo", "/usr/bin/false", &[]);
        let cookie = login(&h);
        automatic(&get(&h, &cookie, "/api/settings")["settings"]);
        assert_eq!(run_view(&h, &cookie, &run)["herdr_target"], pin);
        // No actual agent can start through /usr/bin/false. Admission itself
        // proves Automatic no longer falls back to the stale unsupported Core.
        let (status, result) = post(
            &h,
            &cookie,
            &format!("/api/workstreams/{workstream}/runs"),
            r#"{"cwd":"/tmp","cli":"codex"}"#,
        );
        assert_eq!(status, 200, "{result}");
        assert_eq!(result["run"]["herdr_target"]["backend"], "tui");
    }
    #[test]
    fn unrelated_saves_preserve_legacy_core_but_explicit_automatic_replaces_it_durably() {
        let dir = tempfile::tempdir().unwrap();
        let (_, run, pin) = fixture(dir.path(), true);
        let h = start_bin(dir.path(), "demo", "/usr/bin/false", &[]);
        let cookie = login(&h);
        let untouched = save(&h, &cookie, |c| {
            c["defaults"]["agent_kind"] = "research".into()
        });
        assert!(untouched["stored"]["local_target"].is_null());
        assert_eq!(untouched["stored"]["local_target_selected"], false);
        assert_eq!(
            untouched["resolved_targets"]["local"]["session"],
            "legacy-core"
        );
        drop(h);
        let h = start_bin(dir.path(), "demo", "/usr/bin/false", &[]);
        let cookie = login(&h);
        let view = get(&h, &cookie, "/api/settings")["settings"].clone();
        assert_eq!(view["resolved_targets"]["local"]["session"], "legacy-core");
        automatic(&save(&h, &cookie, |c| {
            assert!(c["local_target"].is_null());
            c["local_target_selected"] = true.into();
        }));
        assert_eq!(run_view(&h, &cookie, &run)["herdr_target"], pin);
        drop(h);
        let h = start_bin(dir.path(), "demo", "/usr/bin/false", &[]);
        let cookie = login(&h);
        automatic(&get(&h, &cookie, "/api/settings")["settings"]);
        assert_eq!(run_view(&h, &cookie, &run)["herdr_target"], pin);
    }
}

#[test]
fn mcp_batch_answers_notes_subset_and_idempotent_http_save() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let (_, v) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    let run = v["run"]["id"].as_str().unwrap();
    let config = dir
        .path()
        .canonicalize()
        .unwrap()
        .join(format!("state/mcp/{run}.json"));
    let mut mcp = McpClient::from_config(config.to_str().unwrap());
    let request = serde_json::json!({"request_id":"batch-one","questions":[{"text":"First?","choices":["a","b"],"recommendation":"a"},{"text":"Second?"}]});
    let (error, text) = mcp.tool("drover_ask_question_batch", request.clone());
    assert!(!error, "{text}");
    let result: serde_json::Value = serde_json::from_str(&text).unwrap();
    let view = &result["view"];
    let batch = view["batch"]["id"].as_str().unwrap();
    let qid = view["questions"][0]["id"].as_str().unwrap();
    let (error, retry) = mcp.tool("drover_ask_question_batch", request);
    assert!(!error);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&retry).unwrap()["view"]["batch"]["id"],
        batch
    );
    let payload = serde_json::json!({"request_id":"answer-one","version":1,"answers":[{"question_id":qid,"answer":"b","note":"individual note"}],"shared_note":"shared note"});
    let host = format!("127.0.0.1:{}", h.port);
    let path = format!("/api/question-batches/{batch}/answer");
    for _ in 0..2 {
        let (status, _, body) = req(
            h.port,
            "POST",
            &path,
            &host,
            Some(&cookie),
            Some(&payload.to_string()),
        );
        assert_eq!(status, 200, "{body}");
    }
    let mut altered = payload.clone();
    altered["answers"][0]["answer"] = serde_json::json!("a");
    assert_eq!(
        req(
            h.port,
            "POST",
            &path,
            &host,
            Some(&cookie),
            Some(&altered.to_string())
        )
        .0,
        400
    );
    let (error, text) = mcp.tool(
        "drover_get_question_batch",
        serde_json::json!({"batch_id":batch}),
    );
    assert!(!error, "{text}");
    let received: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(received["questions"][0]["text"], "First?");
    assert_eq!(received["questions"][0]["answer"], "b");
    assert_eq!(received["questions"][0]["note"], "individual note");
    assert_eq!(received["questions"][0]["shared_note"], "shared note");
    assert_eq!(received["questions"][1]["status"], "waiting");
    for _ in 0..50 {
        if questions(&h, &cookie)
            .as_array()
            .unwrap()
            .iter()
            .any(|q| q["id"] == qid && q["status"] == "delivered")
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("batch delivery was not acknowledged");
}

#[test]
fn source_worker_context_reaches_real_bridge_for_each_local_cli_without_task_rewrite() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "demo");
    let cookie = login(&h);
    let (p, w) = planning_project(&h, &cookie, root.path(), "local");
    let map = register_synthetic_map(&h, &cookie, &p, &w, "local");
    let expected = map_preview(&h, &cookie, &map, 1);
    let (status, value) = post(
        &h,
        &cookie,
        "/api/source-launches",
        &serde_json::json!({"request_id":"context-local","expected":expected}).to_string(),
    );
    assert_eq!(status, 200, "{value}");
    let mut run: drover::state::Run = serde_json::from_value(value["run"].clone()).unwrap();
    let task = run.launch.as_ref().unwrap().final_prompt.clone();
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_drover"));
    let socket = hub_socket(state.path());
    for cli in ["claude", "codex", "opencode"] {
        run.cli = cli.into();
        let directory = state.path().join(cli);
        std::fs::create_dir(&directory).unwrap();
        let (args, env) =
            drover::mcp::launch_setup_for_run(&directory, exe, &socket, &run).unwrap();
        let command: Vec<String> = match cli {
            "claude" => {
                let path = &args[args.iter().position(|s| s == "--mcp-config").unwrap() + 1];
                let config: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                config["mcpServers"]["drover"]["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap().into())
                    .collect()
            }
            "codex" => {
                let setting = args
                    .chunks_exact(2)
                    .find_map(|p| p[1].strip_prefix("mcp_servers.drover.args="))
                    .unwrap();
                serde_json::from_str(setting).unwrap()
            }
            _ => {
                let config: serde_json::Value =
                    serde_json::from_str(env[0].strip_prefix("OPENCODE_CONFIG_CONTENT=").unwrap())
                        .unwrap();
                config["mcp"]["servers"]["drover"]["command"]
                    .as_array()
                    .unwrap()[1..]
                    .iter()
                    .map(|v| v.as_str().unwrap().into())
                    .collect()
            }
        };
        let mut client = McpClient::from_command(exe.to_str().unwrap(), &command);
        assert_eq!(
            client.worker_context(),
            serde_json::json!({"run_id":run.id,"claim_id":"context-local","map_id":map,"ticket":1}),
            "{cli}"
        );
        assert_eq!(run.launch.as_ref().unwrap().final_prompt, task);
    }
    let context=serde_json::json!({"run_id":"different-run","claim_id":"context-local","map_id":map,"ticket":1}).to_string();
    let output = Command::new(exe)
        .args([
            "mcp",
            "--socket",
            socket.to_str().unwrap(),
            "--run",
            &run.id,
            "--worker-context",
            &context,
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("another run"));
}

#[test]
fn the_ui_post_archives_a_stale_run_unverified_without_touching_markdown() {
    // Synthetic: a run recorded on `drover-demo`, a hub on `demo`. The POST body is
    // exactly what the UI sends; map Markdown stays byte-identical.
    let dir = tempfile::tempdir().unwrap();
    let markdown = dir.path().join("map.md");
    std::fs::write(&markdown, "# Map\nStatus: claimed\n").unwrap();
    let before = std::fs::read(&markdown).unwrap();
    let run = |id: &str| {
        serde_json::json!({"id":id,"workstream_id":"w","cli":"claude","cwd":"/tmp","status":"running",
        "detail":"Fixture","herdr_session":"drover-demo","herdr_target":{"backend":"tui","session":"drover-demo"},
        "pane_id":"w1:p1","terminal_id":"t-demo","created_ms":1})
    };
    std::fs::write(
        state_file(dir.path()),
        serde_json::json!({"projects":[{"id":"p","name":"P"}],"workstreams":[{"id":"w","project_id":"p","name":"W"}],
        "runs":[run("stale"),run("stale2")]})
        .to_string(),
    )
    .unwrap();
    // The recorded session answers like a stopped Herdr server; others use the fixture.
    let stub = dir.path().join("herdr-stub");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\nif [ \"$2\" = drover-demo ]; then echo '{{\"error\":{{\"code\":\"server_not_running\",\"message\":\"no herdr server is running\"}}}}' >&2; exit 1; fi\nexec '{FAKE_HERDR}' \"$@\"\n"
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let h = start_bin(dir.path(), "demo", stub.to_str().unwrap(), &[]);
    let cookie = login(&h);
    let (status, body) = post(&h, &cookie, "/api/runs/stale/archive", r#"{"anyway":true}"#);
    assert_ne!(status, 200, "plain archive refuses: {body}");
    let (status, body) = post(
        &h,
        &cookie,
        "/api/runs/stale/archive",
        r#"{"unverified_ack":true}"#,
    );
    assert_eq!(
        status, 400,
        "the acknowledgement does not silently drop anyway: {body}"
    );
    let (status, body) = post(
        &h,
        &cookie,
        "/api/scopes/lifecycle",
        r#"{"scope":{"kind":"workstream","id":"w"},"archived":false,"unverified_ack":true}"#,
    );
    assert_eq!(status, 400, "{body}");
    let (status, body) = post(
        &h,
        &cookie,
        "/api/runs/stale/archive",
        r#"{"anyway":true,"unverified_ack":true}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body["run"]["archived_ms"].is_number(), "{body}");
    let (status, body) = post(
        &h,
        &cookie,
        "/api/scopes/lifecycle",
        r#"{"scope":{"kind":"workstream","id":"w"},"archived":true,"anyway":true,"unverified_ack":true}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let state = json(&std::fs::read_to_string(state_file(dir.path())).unwrap());
    assert!(state["unverified_archives"]["stale"].is_object(), "{state}");
    assert!(
        state["unverified_archives"]["stale2"].is_object(),
        "{state}"
    );
    assert_eq!(std::fs::read(&markdown).unwrap(), before);
}

/// Synthetic proof: a real hub process and the synthetic Herdr fixture, driven
/// over the hub socket. The HTTP routes are not part of this slice.
mod owner_prompts {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;

    fn op(dir: &std::path::Path, request: serde_json::Value) -> serde_json::Value {
        let mut stream = UnixStream::connect(hub_socket(dir)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        writeln!(stream, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        json(&line)
    }
    fn states(dir: &std::path::Path) -> Vec<String> {
        op(
            dir,
            serde_json::json!({"op":"owner_prompts","run_id":"run-a"}),
        )["owner_prompts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                format!(
                    "{}:{}",
                    p["request_id"].as_str().unwrap(),
                    p["state"].as_str().unwrap()
                )
            })
            .collect()
    }
    fn wait_for(dir: &std::path::Path, want: &[&str]) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let got = states(dir);
            if got == want {
                return;
            }
            assert!(Instant::now() < deadline, "wanted {want:?}, got {got:?}");
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    #[test]
    fn queued_prompts_wait_for_idle_resume_after_restart_and_are_never_sent_twice() {
        let dir = tempfile::tempdir().unwrap();
        let panes = dir.path().join("panes.json");
        let log = dir.path().join("herdr.log");
        let write_panes = |status: &str| {
            std::fs::write(
                &panes,
                serde_json::json!({"panes":[{"pane_id":"w1:p1","terminal_id":"term_a","agent":"claude","agent_session":"sess-1","agent_status":status}]}).to_string(),
            )
            .unwrap();
        };
        write_panes("working");
        std::fs::write(
            state_file(dir.path()),
            serde_json::json!({
                "projects":[{"id":"p","name":"P"}],
                "workstreams":[{"id":"w","project_id":"p","name":"W"}],
                "runs":[{"id":"run-a","workstream_id":"w","cli":"claude","cwd":"/tmp","status":"running","detail":"Fixture","herdr_session":"demo","pane_id":"w1:p1","terminal_id":"term_a","agent_session":"sess-1","created_ms":1}]
            })
            .to_string(),
        )
        .unwrap();
        let env = [
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ];
        let hub = start_with(dir.path(), "demo", &env);
        for (id, text) in [("req-1", "first prompt"), ("req-2", "second prompt")] {
            let reply = op(
                dir.path(),
                serde_json::json!({"op":"queue_owner_prompt","run_id":"run-a","request_id":id,"content":text}),
            );
            assert_eq!(reply["ok"], true, "{reply}");
        }
        assert_eq!(states(dir.path()), ["req-1:queued", "req-2:queued"]);
        let again = op(
            dir.path(),
            serde_json::json!({"op":"queue_owner_prompt","run_id":"run-a","request_id":"req-1","content":"first prompt"}),
        );
        assert_eq!(
            again["owner_prompts"].as_array().unwrap().len(),
            2,
            "{again}"
        );
        drop(hub);
        // A restart keeps the queue and sends nothing while the run is busy.
        let hub = start_with(dir.path(), "demo", &env);
        assert_eq!(states(dir.path()), ["req-1:queued", "req-2:queued"]);
        write_panes("idle");
        wait_for(dir.path(), &["req-1:submitted", "req-2:queued"]);
        // A submitted head holds the queue until a turn is observed.
        write_panes("working");
        wait_for(dir.path(), &["req-1:delivered", "req-2:queued"]);
        write_panes("idle");
        wait_for(dir.path(), &["req-1:delivered", "req-2:submitted"]);
        drop(hub);
        // Submitted prompts stay submitted and are never sent again.
        let _hub = start_with(dir.path(), "demo", &env);
        std::thread::sleep(Duration::from_secs(5));
        assert_eq!(states(dir.path()), ["req-1:delivered", "req-2:submitted"]);
        let sent = std::fs::read_to_string(&log).unwrap();
        let prompts: Vec<_> = sent
            .lines()
            .filter(|l| l.contains("agent prompt"))
            .collect();
        assert_eq!(prompts.len(), 2, "{prompts:?}");
        assert!(prompts[0].contains("first prompt") && prompts[1].contains("second prompt"));
        let detail = op(
            dir.path(),
            serde_json::json!({"op":"run_detail_v1","run_id":"run-a"}),
        );
        assert_eq!(
            detail["run"]["owner_prompts"].as_array().unwrap().len(),
            2,
            "{detail}"
        );
        let summary = op(dir.path(), serde_json::json!({"op":"run_summaries_v1"}));
        assert!(!summary.to_string().contains("first prompt"), "{summary}");
        let ledger = std::fs::read_to_string(ledger_file(dir.path())).unwrap();
        assert!(
            !ledger.contains("first prompt") && ledger.contains("owner_prompt"),
            "{ledger}"
        );
    }

    #[test]
    fn an_edited_queued_prompt_keeps_its_place_survives_restart_and_sends_the_new_text_once() {
        let dir = tempfile::tempdir().unwrap();
        let panes = dir.path().join("panes.json");
        let log = dir.path().join("herdr.log");
        let write_panes = |status: &str| {
            std::fs::write(
                &panes,
                serde_json::json!({"panes":[{"pane_id":"w1:p1","terminal_id":"term_a","agent":"claude","agent_session":"sess-1","agent_status":status}]}).to_string(),
            )
            .unwrap();
        };
        write_panes("working");
        std::fs::write(
            state_file(dir.path()),
            serde_json::json!({
                "projects":[{"id":"p","name":"P"}],
                "workstreams":[{"id":"w","project_id":"p","name":"W"}],
                "runs":[{"id":"run-a","workstream_id":"w","cli":"claude","cwd":"/tmp","status":"running","detail":"Fixture","herdr_session":"demo","pane_id":"w1:p1","terminal_id":"term_a","agent_session":"sess-1","created_ms":1}]
            })
            .to_string(),
        )
        .unwrap();
        let env = [
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
        ];
        let hub = start_with(dir.path(), "demo", &env);
        for (id, text) in [("req-1", "first prompt"), ("req-2", "second prompt")] {
            op(
                dir.path(),
                serde_json::json!({"op":"queue_owner_prompt","run_id":"run-a","request_id":id,"content":text}),
            );
        }
        let edited = op(
            dir.path(),
            serde_json::json!({"op":"edit_owner_prompt","run_id":"run-a","request_id":"req-1","content":"EDITED_TEXT"}),
        );
        assert_eq!(edited["ok"], true, "{edited}");
        assert_eq!(edited["owner_prompts"][0]["request_id"], "req-1");
        assert_eq!(edited["owner_prompts"][0]["revision"], 1);
        assert_eq!(edited["owner_prompts"][0]["content"], "EDITED_TEXT");
        assert_eq!(
            edited["owner_prompts"][1]
                .get("revision")
                .and_then(|v| v.as_u64()),
            Some(0)
        );
        let refused = op(
            dir.path(),
            serde_json::json!({"op":"edit_owner_prompt","run_id":"run-a","request_id":"req-1","content":"x\u{1b}"}),
        );
        assert_eq!(refused["ok"], false, "{refused}");
        drop(hub);
        let _hub = start_with(dir.path(), "demo", &env);
        let after = op(
            dir.path(),
            serde_json::json!({"op":"owner_prompts","run_id":"run-a"}),
        );
        assert_eq!(after["owner_prompts"][0]["revision"], 1, "{after}");
        assert_eq!(states(dir.path()), ["req-1:queued", "req-2:queued"]);
        write_panes("idle");
        wait_for(dir.path(), &["req-1:submitted", "req-2:queued"]);
        let sent = std::fs::read_to_string(&log).unwrap();
        let prompts: Vec<_> = sent
            .lines()
            .filter(|l| l.contains("agent prompt"))
            .collect();
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert!(prompts[0].contains("EDITED_TEXT") && !sent.contains("first prompt"));
        // Once sent, the prompt can no longer be edited.
        let late = op(
            dir.path(),
            serde_json::json!({"op":"edit_owner_prompt","run_id":"run-a","request_id":"req-1","content":"too late"}),
        );
        assert_eq!(late["ok"], false, "{late}");
        let ledger = std::fs::read_to_string(ledger_file(dir.path())).unwrap();
        assert!(!ledger.contains("EDITED_TEXT"), "{ledger}");
    }

    #[test]
    fn the_owner_prompt_routes_need_login_and_cannot_name_an_origin() {
        let dir = tempfile::tempdir().unwrap();
        let panes = dir.path().join("panes.json");
        std::fs::write(
            &panes,
            serde_json::json!({"panes":[{"pane_id":"w1:p1","terminal_id":"term_a","agent":"claude","agent_session":"sess-1","agent_status":"working"}]}).to_string(),
        )
        .unwrap();
        std::fs::write(
            state_file(dir.path()),
            serde_json::json!({
                "projects":[{"id":"p","name":"P"}],
                "workstreams":[{"id":"w","project_id":"p","name":"W"}],
                "runs":[{"id":"run-a","workstream_id":"w","cli":"claude","cwd":"/tmp","status":"running","detail":"Fixture","herdr_session":"demo","pane_id":"w1:p1","terminal_id":"term_a","agent_session":"sess-1","created_ms":1}]
            })
            .to_string(),
        )
        .unwrap();
        let hub = start_with(
            dir.path(),
            "demo",
            &[("FAKE_HERDR_PANES", panes.to_str().unwrap())],
        );
        let host = format!("127.0.0.1:{}", hub.port);
        let path = "/api/runs/run-a/owner-prompts";
        let (status, _, _) = req(hub.port, "GET", path, &host, None, None);
        assert_eq!(status, 401, "owner prompts need the owner session");
        let (status, _, _) = req(
            hub.port,
            "POST",
            path,
            &host,
            None,
            Some(r#"{"request_id":"r1","content":"x"}"#),
        );
        assert_eq!(status, 401);
        let cookie = login(&hub);
        let body = |extra: &str| format!(r#"{{"request_id":"r1","content":"hello"{extra}}}"#);
        // The endpoint takes no origin, so naming one is refused and creates nothing.
        for extra in [
            r#","origin":"agent""#,
            r#","origin":"owner""#,
            r#","state":"delivered""#,
        ] {
            let (status, _, reply) = req(
                hub.port,
                "POST",
                path,
                &host,
                Some(&cookie),
                Some(&body(extra)),
            );
            assert!((400..500).contains(&status), "{status} {reply}");
        }
        let (_, _, listed) = req(hub.port, "GET", path, &host, Some(&cookie), None);
        assert_eq!(
            json(&listed)["owner_prompts"].as_array().unwrap().len(),
            0,
            "{listed}"
        );
        let (status, _, reply) = req(
            hub.port,
            "POST",
            path,
            &host,
            Some(&cookie),
            Some(&body("")),
        );
        assert_eq!(status, 200, "{reply}");
        let record = &json(&reply)["owner_prompts"][0];
        assert_eq!(
            (record["origin"].as_str(), record["state"].as_str()),
            (Some("owner"), Some("queued"))
        );
        assert_eq!(json(&reply)["send"]["enabled"], true);
        // A repeated request ID returns the existing record.
        let (status, _, again) = req(
            hub.port,
            "POST",
            path,
            &host,
            Some(&cookie),
            Some(&body("")),
        );
        assert_eq!(status, 200);
        assert_eq!(json(&again)["owner_prompts"].as_array().unwrap().len(), 1);
        let (status, _, _) = req(
            hub.port,
            "POST",
            path,
            &host,
            Some(&cookie),
            Some(r#"{"request_id":"r1","content":"different"}"#),
        );
        assert!((400..500).contains(&status));
        // The summary list carries no bodies; run detail does.
        let (_, _, summaries) = req(
            hub.port,
            "GET",
            "/api/run-summaries/v1",
            &host,
            Some(&cookie),
            None,
        );
        assert!(!summaries.contains("hello"), "{summaries}");
        let (_, _, detail) = req(
            hub.port,
            "GET",
            "/api/runs/run-a/detail/v1",
            &host,
            Some(&cookie),
            None,
        );
        assert_eq!(
            json(&detail)["run"]["owner_prompts"][0]["content"],
            "hello",
            "{detail}"
        );
        let drop = format!("{path}/r1/drop");
        let (status, _, _) = req(
            hub.port,
            "POST",
            &drop,
            &host,
            Some(&cookie),
            Some(r#"{"origin":"agent"}"#),
        );
        assert!((400..500).contains(&status));
        let (status, _, reply) = req(hub.port, "POST", &drop, &host, Some(&cookie), Some("{}"));
        assert_eq!(status, 200, "{reply}");
        assert_eq!(json(&reply)["owner_prompts"][0]["state"], "dropped");
        // Edit: login required, unknown fields refused, success, and a refused state.
        let edit_path = |id: &str| format!("{path}/{id}/edit");
        let (_, _, _) = req(
            hub.port,
            "POST",
            path,
            &host,
            Some(&cookie),
            Some(r#"{"request_id":"r2","content":"before"}"#),
        );
        let edit = edit_path("r2");
        let (status, _, _) = req(
            hub.port,
            "POST",
            &edit,
            &host,
            None,
            Some(r#"{"content":"after"}"#),
        );
        assert_eq!(status, 401, "edit needs the owner session");
        for extra in [
            r#","origin":"agent""#,
            r#","state":"delivered""#,
            r#","request_id":"x""#,
        ] {
            let (status, _, _) = req(
                hub.port,
                "POST",
                &edit,
                &host,
                Some(&cookie),
                Some(&format!(r#"{{"content":"after"{extra}}}"#)),
            );
            assert!((400..500).contains(&status), "{extra}");
        }
        let (_, _, unchanged) = req(hub.port, "GET", path, &host, Some(&cookie), None);
        assert_eq!(json(&unchanged)["owner_prompts"][1]["content"], "before");
        let (status, _, reply) = req(
            hub.port,
            "POST",
            &edit,
            &host,
            Some(&cookie),
            Some(r#"{"content":"after"}"#),
        );
        assert_eq!(status, 200, "{reply}");
        assert_eq!(json(&reply)["owner_prompts"][1]["content"], "after");
        assert_eq!(json(&reply)["owner_prompts"][1]["revision"], 1);
        // A dropped prompt is a refused state.
        let (status, _, reply) = req(
            hub.port,
            "POST",
            &edit_path("r1"),
            &host,
            Some(&cookie),
            Some(r#"{"content":"too late"}"#),
        );
        assert!((400..500).contains(&status), "{reply}");
        assert!(reply.contains("dropped"), "{reply}");
    }
}

// ---- Owned local Markview sessions (R07) ----
// SYNTHETIC: a stand-in `markview` (python3) that mimics the observed command line,
// daemon launch, argv, `Review:` stdout and gate exit codes. The `real_markview_*`
// test below uses the installed binary instead and is labeled real.
const FAKE_MARKVIEW: &str = r##"#!/usr/bin/env python3
import os, socket, subprocess, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[1:]
def read(name):
    try:
        return open(os.path.join(HERE, name)).read().strip()
    except OSError:
        return ''
FLAGS = "--serve --annotate --daemon --review --annotations --recurse --port --no-open --gate"
if args[:1] == ['--help']:
    print("Usage: markview " + ("--serve --review --port" if read('mode') == 'old' else FLAGS))
    sys.exit(0)
port = int(args[args.index('--port') + 1]) if '--port' in args else 7878
target = args[-1]
if '--annotations' in args:
    print(read('annotations') or 'No open annotations in the reviewed collection.')
    sys.exit(0)
def outside():
    if os.path.isdir(target):
        root = os.path.realpath(target)
        for d, _, files in os.walk(target):
            for f in files:
                p = os.path.join(d, f)
                if os.path.islink(p) and not os.path.realpath(p).startswith(root + os.sep):
                    return 'served document resolves outside root: ' + os.path.relpath(p, target)
if '--daemon' in args:
    rest = [a for a in args if a != '--daemon']
    child = subprocess.Popen([sys.executable, os.path.abspath(__file__)] + rest, start_new_session=True,
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(100):
        time.sleep(0.05)
        if child.poll() is not None:
            break
        try:
            socket.create_connection(('127.0.0.1', port), 0.2).close()
            print('markview: serving in background (pid %d) at http://localhost:%d' % (child.pid, port))
            sys.exit(0)
        except OSError:
            pass
    sys.stderr.write('markview: background server for port %d exited before it started serving\n' % port)
    sys.exit(1)
reason = outside()
if reason:
    open('.markview-serve-%d.log' % port, 'w').write('markview: ' + reason + '\n')
    sys.exit(1)
server = socket.socket()
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(('127.0.0.1', port))
server.listen(8)
server.settimeout(0.1)
stop = time.time() + 180
while time.time() < stop:
    if '--review' in args:
        verdict = read('verdict')
        if verdict == 'approved':
            print('Review: approved (0 open comments in 0 documents)'); sys.stdout.flush(); sys.exit(0)
        if verdict == 'changes':
            print('Review: changes requested (1 open comment in 1 document)'); sys.stdout.flush(); sys.exit(2)
        if verdict == 'gate2':
            sys.exit(2)
        if verdict == 'none':
            sys.exit(1)
    try:
        conn, _ = server.accept()
        conn.recv(1024)
        conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok')
        conn.close()
    except OSError:
        pass
"##;

struct MarkviewFixture {
    dir: tempfile::TempDir,
}
impl MarkviewFixture {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("markview");
        std::fs::write(&bin, FAKE_MARKVIEW).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { dir }
    }
    fn bin(&self) -> String {
        self.dir
            .path()
            .join("markview")
            .to_string_lossy()
            .into_owned()
    }
    fn set(&self, name: &str, value: &str) {
        std::fs::write(self.dir.path().join(name), value).unwrap();
    }
}

fn markview_pid(state_dir: &std::path::Path, id: &serde_json::Value) -> u64 {
    let state = json(&std::fs::read_to_string(state_file(state_dir)).unwrap());
    state["artifact_data"]["markview"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == *id)
        .unwrap_or_else(|| panic!("no recorded session {id}"))["pid"]
        .as_u64()
        .unwrap()
}
/// Stops every Markview this test started, verifying PID start time and argv first, even
/// when an assertion failed. It never signals a process it cannot verify as its own.
struct SessionReaper(std::path::PathBuf);
impl Drop for SessionReaper {
    fn drop(&mut self) {
        let Ok(text) = std::fs::read_to_string(state_file(&self.0)) else {
            return;
        };
        let state = json(&text);
        for session in state["artifact_data"]["markview"]["sessions"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Ok(session) =
                serde_json::from_value::<drover::artifacts::MarkviewSession>(session.clone())
            {
                if session.running() {
                    let _ = drover::artifacts::stop_markview_process(&session);
                }
            }
        }
    }
}
fn markview_port_open(port: u64) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port as u16)),
        Duration::from_millis(300),
    )
    .is_ok()
}
fn wait_for_state(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}
fn markview_args(pid: u64) -> String {
    let out = Command::new("ps")
        .args(["-o", "args=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}
/// Attach a local file or directory to a fresh project; returns (project, artifact).
fn attach_local(h: &Hub, cookie: &str, path: &std::path::Path) -> (String, String) {
    let (_, project) = post(h, cookie, "/api/projects", r#"{"name":"Markview"}"#);
    let project_id = project["project"]["id"].as_str().unwrap().to_string();
    let body = serde_json::json!({"scope":{"kind":"project","id":project_id},"reference":{"kind":"file","host":"local","path":path},"group":"doc"}).to_string();
    let (status, attached) = post(h, cookie, "/api/artifacts/attach", &body);
    assert_eq!(status, 200, "{attached}");
    let id = attached["artifact"]["id"].as_str().unwrap().to_string();
    (project_id, id)
}
fn open_markview(h: &Hub, cookie: &str, artifact: &str, review: bool) -> (u16, serde_json::Value) {
    post(
        h,
        cookie,
        &format!("/api/artifacts/{artifact}/markview"),
        &format!(r#"{{"review":{review}}}"#),
    )
}
fn markview_data(h: &Hub, cookie: &str) -> serde_json::Value {
    get(h, cookie, "/api/artifacts")["artifact_data"]["markview"].clone()
}
fn stop_markview(h: &Hub, cookie: &str, session: &str) -> (u16, serde_json::Value) {
    post(h, cookie, &format!("/api/markview/{session}/stop"), "{}")
}

#[test]
fn synthetic_markview_sessions_open_reuse_record_comments_and_stop_verified() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("design.md"), "# Design\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("design.md"));
    let (status, opened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{opened}");
    let session = &opened["session"];
    let (port, pid) = (
        session["port"].as_u64().unwrap(),
        markview_pid(dir.path(), &session["id"]),
    );
    assert_eq!(opened["reused"], false);
    assert_eq!(opened["url"], format!("http://127.0.0.1:{port}/"));
    assert_eq!(session["root"], docs.to_string_lossy().as_ref());
    assert_eq!(session["annotate"], true);
    assert!(
        docs.join(".markview").is_dir(),
        "Drover creates .markview at the root"
    );
    assert!(session["notice"]
        .as_str()
        .unwrap()
        .contains("never deletes"));
    assert!(markview_port_open(port));
    let args = markview_args(pid);
    assert!(
        args.contains("--serve") && args.contains("--annotate") && !args.contains("--recurse"),
        "{args}"
    );
    assert!(
        args.contains(docs.join("design.md").to_str().unwrap()),
        "{args}"
    );
    assert!(args.contains(&format!("--port {port}")), "{args}");
    // Reopen reuses the verified session.
    let (_, again) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(
        (
            again["reused"].clone(),
            serde_json::Value::from(markview_pid(dir.path(), &again["session"]["id"]))
        ),
        (true.into(), pid.into())
    );
    assert_eq!(
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Drover never reaches into Markview's own state or token.
    assert!(!serde_json::to_string(&markview_data(&h, &cookie))
        .unwrap()
        .to_lowercase()
        .contains("token"));
    let id = session["id"].as_str().unwrap();
    let (status, stopped) = stop_markview(&h, &cookie, id);
    assert_eq!(status, 200, "{stopped}");
    wait_for_state("the listener to close", Duration::from_secs(5), || {
        !markview_port_open(port)
    });
    assert_eq!(markview_args(pid), "", "the verified process is gone");
    let data = markview_data(&h, &cookie);
    assert_eq!(data["sessions"].as_array().map_or(0, Vec::len), 0);
    assert!(
        docs.join(".markview").is_dir(),
        "a created .markview is never deleted"
    );
    assert_eq!(
        data["created_dirs"][0],
        docs.to_string_lossy().as_ref(),
        "creation stays recorded"
    );
    // A reopen starts a new session and does not claim to have created the directory again.
    let (_, fresh) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(fresh["reused"], false);
    assert!(!fresh["session"]["notice"].as_str().unwrap_or("").is_empty());
    stop_markview(&h, &cookie, fresh["session"]["id"].as_str().unwrap());
}

#[test]
fn synthetic_markview_reports_actionable_source_dependency_and_boundary_failures() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let base = std::fs::canonicalize(work.path()).unwrap();
    let docs = base.join("docs");
    std::fs::create_dir_all(docs.join("sub")).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    std::fs::write(docs.join("sub/b.md"), "# B\n").unwrap();
    std::fs::create_dir_all(base.join("outside")).unwrap();
    std::fs::write(base.join("outside/secret.md"), "# S\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    // A collection: the attached directory is the root and opens recursively.
    let (project, collection) = attach_local(&h, &cookie, &docs);
    let (status, opened) = open_markview(&h, &cookie, &collection, false);
    assert_eq!(status, 200, "{opened}");
    assert!(
        markview_args(markview_pid(dir.path(), &opened["session"]["id"])).contains("--recurse")
    );
    assert_eq!(opened["session"]["collection"], true);
    stop_markview(&h, &cookie, opened["session"]["id"].as_str().unwrap());
    // Markview's own refusal to follow a link out of the root is reported, not hidden.
    std::os::unix::fs::symlink(base.join("outside/secret.md"), docs.join("escape.md")).unwrap();
    let (status, refused) = open_markview(&h, &cookie, &collection, false);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("resolves outside root: escape.md"),
        "{refused}"
    );
    assert_eq!(
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .map_or(0, Vec::len),
        0
    );
    std::fs::remove_file(docs.join("escape.md")).unwrap();
    // Missing source.
    let (_, single) = {
        let body = serde_json::json!({"scope":{"kind":"project","id":project},"reference":{"kind":"file","host":"local","path":docs.join("a.md")},"group":"doc"}).to_string();
        let (_, v) = post(&h, &cookie, "/api/artifacts/attach", &body);
        (
            project.clone(),
            v["artifact"]["id"].as_str().unwrap().to_string(),
        )
    };
    std::fs::remove_file(docs.join("a.md")).unwrap();
    let (status, gone) = open_markview(&h, &cookie, &single, false);
    assert_eq!(status, 400);
    assert!(
        gone["error"].as_str().unwrap().contains("Source missing"),
        "{gone}"
    );
    assert!(gone["error"].as_str().unwrap().contains("detach"), "{gone}");
    // Changed source: the attached path becomes a link that leaves the root.
    std::os::unix::fs::symlink(base.join("outside/secret.md"), docs.join("a.md")).unwrap();
    let (status, changed) = open_markview(&h, &cookie, &single, false);
    assert_eq!(status, 400);
    assert!(
        changed["error"]
            .as_str()
            .unwrap()
            .contains("Source changed"),
        "{changed}"
    );
    // Missing and too-old Markview.
    tools.set("mode", "old");
    let (status, old) = open_markview(&h, &cookie, &collection, false);
    assert_eq!(status, 400);
    assert!(
        old["error"]
            .as_str()
            .unwrap()
            .contains("Markview missing or too old"),
        "{old}"
    );
    std::fs::remove_file(tools.dir.path().join("markview")).unwrap();
    let (status, missing) = open_markview(&h, &cookie, &collection, false);
    assert_eq!(status, 400);
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("Markview missing or too old"),
        "{missing}"
    );
    // Remote hosts and URLs are not opened here.
    let body = serde_json::json!({"scope":{"kind":"project","id":project},"reference":{"kind":"url","url":"https://example.test/x.md"},"group":"link"}).to_string();
    let (_, url) = post(&h, &cookie, "/api/artifacts/attach", &body);
    let (status, refused) =
        open_markview(&h, &cookie, url["artifact"]["id"].as_str().unwrap(), false);
    assert_eq!(status, 400);
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("URL artifacts keep their links"),
        "{refused}"
    );
}

#[test]
fn synthetic_markview_falls_back_to_a_read_only_session_and_says_so() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let locked = ReadOnlyDirectory::new(&docs);
    let (status, opened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{opened}");
    let session = &opened["session"];
    assert_eq!(
        (session["read_only"].clone(), session["annotate"].clone()),
        (true.into(), false.into())
    );
    assert!(
        session["notice"]
            .as_str()
            .unwrap()
            .contains("Read-only session"),
        "{opened}"
    );
    let args = markview_args(markview_pid(dir.path(), &session["id"]));
    assert!(
        args.contains("--serve") && !args.contains("--annotate"),
        "{args}"
    );
    assert!(!docs.join(".markview").exists());
    assert_eq!(
        markview_data(&h, &cookie)["created_dirs"]
            .as_array()
            .map_or(0, Vec::len),
        0
    );
    // A review needs to save comments, so it refuses instead of silently losing them.
    let (status, review) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(status, 400);
    assert!(
        review["error"]
            .as_str()
            .unwrap()
            .contains("Review needs to save comments"),
        "{review}"
    );
    stop_markview(&h, &cookie, session["id"].as_str().unwrap());
    drop(locked);
}

#[test]
fn synthetic_markview_idle_sessions_stop_and_reopen() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    // The 30-minute default is overridden only so the sweep can be observed.
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("DROVER_MARKVIEW_IDLE_SECS", "1"),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (_, opened) = open_markview(&h, &cookie, &artifact, false);
    let (port, pid) = (
        opened["session"]["port"].as_u64().unwrap(),
        markview_pid(dir.path(), &opened["session"]["id"]),
    );
    wait_for_state(
        "the idle sweep to stop the session",
        Duration::from_secs(20),
        || {
            !markview_port_open(port)
                && markview_data(&h, &cookie)["sessions"]
                    .as_array()
                    .is_none_or(|s| s.is_empty())
        },
    );
    assert_eq!(markview_args(pid), "");
    let (status, reopened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{reopened}");
    assert_eq!(reopened["reused"], false);
    stop_markview(&h, &cookie, reopened["session"]["id"].as_str().unwrap());
    assert_eq!(MARKVIEW_IDLE_DEFAULT_MINUTES, 30);
}
const MARKVIEW_IDLE_DEFAULT_MINUTES: u64 = drover::artifacts::MARKVIEW_IDLE_MS / 60_000;

#[test]
fn synthetic_markview_review_verdicts_use_stdout_then_exit_code_then_annotations() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    tools.set("annotations", "a.md:3 please fix this");
    for (control, outcome, source) in [
        ("approved", "approved", "review_stdout"),
        ("changes", "changes_requested", "review_stdout"),
        ("gate2", "changes_requested", "exit_code"),
        ("none", "no_verdict", "annotations"),
    ] {
        tools.set("verdict", "");
        let (status, opened) = open_markview(&h, &cookie, &artifact, true);
        assert_eq!(status, 200, "{opened}");
        let session = &opened["session"];
        assert_eq!(session["kind"], "review");
        let args = markview_args(markview_pid(dir.path(), &session["id"]));
        assert!(
            args.contains("--review") && args.contains("--gate") && args.contains("--no-open"),
            "{args}"
        );
        let id = session["id"].as_str().unwrap().to_string();
        tools.set("verdict", control);
        wait_for_state("the review verdict", Duration::from_secs(15), || {
            markview_data(&h, &cookie)["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["id"] == id.as_str() && s["verdict"].is_object())
        });
        let data = markview_data(&h, &cookie);
        let finished = data["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id.as_str())
            .unwrap();
        assert_eq!(
            (
                finished["verdict"]["outcome"].as_str(),
                finished["verdict"]["source"].as_str()
            ),
            (Some(outcome), Some(source)),
            "{control}"
        );
        assert!(finished["ended_ms"].is_u64());
        if control == "none" {
            assert!(finished["verdict"]["detail"]
                .as_str()
                .unwrap()
                .contains("please fix this"));
        }
    }
}

// REAL: the installed `markview` binary, real processes and loopback HTTP. Skips (printing why)
// when Markview is not installed. It never touches the owner's Markview sessions or ports.
#[test]
fn real_markview_serves_a_collection_with_a_drover_owned_comment_store_and_stops_it() {
    let Some(bin) = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|p| p.join("markview"))
            .find(|p| p.is_file())
    }) else {
        eprintln!("SKIPPED real Markview proof: markview is not on PATH");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(docs.join("sub")).unwrap();
    std::fs::write(docs.join("a.md"), "# Real A\n").unwrap();
    std::fs::write(docs.join("sub/b.md"), "# Real B\n").unwrap();
    // Real Markview gets a throwaway HOME so it can never touch the owner's state.
    let home = work.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", bin.to_str().unwrap()),
            ("HOME", home.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs);
    let (status, opened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{opened}");
    let (port, pid) = (
        opened["session"]["port"].as_u64().unwrap(),
        markview_pid(dir.path(), &opened["session"]["id"]),
    );
    // Markview has no bind flag; verify what it actually listens on (lsof when present).
    if let Ok(out) = Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN"])
        .output()
    {
        let listing = String::from_utf8_lossy(&out.stdout).to_string();
        if !listing.is_empty() {
            assert!(
                listing.contains(&format!("127.0.0.1:{port}"))
                    && !listing.contains(&format!("*:{port}")),
                "real Markview must listen on loopback only: {listing}"
            );
        }
    }
    assert!(drover::artifacts::listener_is_loopback_only(port as u16));
    let (code, _, page) = req(
        port as u16,
        "GET",
        "/sub/b.md",
        &format!("127.0.0.1:{port}"),
        None,
        None,
    );
    assert_eq!(code, 200);
    assert!(
        page.contains("Real B"),
        "real Markview served the nested document"
    );
    let args = markview_args(pid);
    assert!(
        args.contains("--serve") && args.contains("--recurse") && args.contains("--annotate"),
        "{args}"
    );
    assert!(docs.join(".markview").is_dir());
    let (_, again) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(again["reused"], true);
    let (status, stopped) = stop_markview(&h, &cookie, opened["session"]["id"].as_str().unwrap());
    assert_eq!(status, 200, "{stopped}");
    wait_for_state("the real listener to close", Duration::from_secs(5), || {
        !markview_port_open(port)
    });
    assert_eq!(markview_args(pid), "");
    assert!(docs.join(".markview").is_dir());
    // A real `--review --gate`: submit the verdict through Markview's own page protocol.
    let (status, review) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(status, 200, "{review}");
    let (port, id) = (
        review["session"]["port"].as_u64().unwrap(),
        review["session"]["id"].as_str().unwrap().to_string(),
    );
    let host = format!("127.0.0.1:{port}");
    let (_, _, page) = req(port as u16, "GET", "/a.md", &host, None, None);
    let between = |text: &str, start: &str, end: &str| {
        let from = text
            .find(start)
            .unwrap_or_else(|| panic!("no {start} in page"))
            + start.len();
        text[from..from + text[from..].find(end).unwrap()].to_string()
    };
    let token = between(&page, "token = \"", "\"");
    let source = between(&page, "data-source-revision=\"", "\"");
    let (_, _, summary) = req(port as u16, "GET", "/_markview/review", &host, None, None);
    let revision = json(&summary)["review_revision"]
        .as_str()
        .unwrap()
        .to_string();
    let form = format!(
        "op=finish&verdict=approved&review_revision={revision}&doc=/a.md&source_revision={source}"
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port as u16)).unwrap();
    write!(stream, "POST /_markview/review HTTP/1.1\r\nHost: {host}\r\nX-Markview-Token: {token}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{form}", form.len()).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.contains("200"), "{reply}");
    wait_for_state("the real review verdict", Duration::from_secs(15), || {
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id.as_str() && s["verdict"].is_object())
    });
    let finished = markview_data(&h, &cookie)["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(
        (
            finished["verdict"]["outcome"].as_str(),
            finished["verdict"]["source"].as_str()
        ),
        (Some("approved"), Some("review_stdout"))
    );
}

#[test]
fn synthetic_markview_never_idle_stops_a_review_that_is_still_waiting() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("DROVER_MARKVIEW_IDLE_SECS", "1"),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (status, opened) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(status, 200, "{opened}");
    let (port, id) = (
        opened["session"]["port"].as_u64().unwrap(),
        opened["session"]["id"].as_str().unwrap().to_string(),
    );
    std::thread::sleep(Duration::from_secs(12));
    assert!(
        markview_port_open(port),
        "a review waiting for a person survives the idle timeout"
    );
    tools.set("verdict", "approved");
    wait_for_state("the verdict", Duration::from_secs(15), || {
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id.as_str() && s["verdict"]["outcome"] == "approved")
    });
}

#[test]
fn synthetic_markview_concurrent_opens_share_one_session() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let port = h.port;
    let results: Vec<_> = (0..2)
        .map(|_| {
            let (cookie, artifact) = (cookie.clone(), artifact.clone());
            std::thread::spawn(move || {
                let host = format!("127.0.0.1:{port}");
                let (status, _, body) = req(
                    port,
                    "POST",
                    &format!("/api/artifacts/{artifact}/markview"),
                    &host,
                    Some(&cookie),
                    Some(r#"{"review":false}"#),
                );
                (status, json(&body))
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|t| t.join().unwrap())
        .collect();
    assert!(results.iter().all(|r| r.0 == 200), "{results:?}");
    assert_eq!(results[0].1["session"]["id"], results[1].1["session"]["id"]);
    let sessions = markview_data(&h, &cookie)["sessions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(sessions.len(), 1);
    stop_markview(&h, &cookie, sessions[0]["id"].as_str().unwrap());
}

#[test]
fn synthetic_markview_refuses_broad_roots_bad_bodies_and_hides_internals() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let base = std::fs::canonicalize(work.path()).unwrap();
    let home = base.join("home");
    std::fs::create_dir_all(home.join("notes")).unwrap();
    std::fs::write(home.join("README.md"), "# home\n").unwrap();
    std::fs::write(home.join("notes/a.md"), "# a\n").unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("HOME", home.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (_, readme) = attach_local(&h, &cookie, &home.join("README.md"));
    let (status, refused) = open_markview(&h, &cookie, &readme, false);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("Choose a narrower folder"),
        "{refused}"
    );
    let (_, notes) = attach_local(&h, &cookie, &home.join("notes/a.md"));
    for body in ["{", r#"{"review":true,"extra":1}"#, r#"{"review":"yes"}"#] {
        let (status, _, reply) = req(
            h.port,
            "POST",
            &format!("/api/artifacts/{notes}/markview"),
            &format!("127.0.0.1:{}", h.port),
            Some(&cookie),
            Some(body),
        );
        assert_eq!(status, 400, "{body}: {reply}");
    }
    assert_eq!(
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .map_or(0, Vec::len),
        0
    );
    let (status, opened) = open_markview(&h, &cookie, &notes, false);
    assert_eq!(status, 200, "{opened}");
    let shown = serde_json::to_string(&markview_data(&h, &cookie)).unwrap() + &opened.to_string();
    assert!(
        !shown.contains(dir.path().to_str().unwrap()),
        "no state-directory path: {shown}"
    );
    assert_eq!(opened["session"]["pid"], 0, "the PID stays server-side");
    stop_markview(&h, &cookie, opened["session"]["id"].as_str().unwrap());
}

#[test]
fn synthetic_markview_a_serve_open_leaves_a_waiting_review_alone_and_the_reverse() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (status, review) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(status, 200, "{review}");
    let review_port = review["session"]["port"].as_u64().unwrap();
    let (status, serve) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{serve}");
    assert!(
        markview_port_open(review_port),
        "a serve open must not stop a waiting review"
    );
    let serve_port = serve["session"]["port"].as_u64().unwrap();
    assert_ne!(review_port, serve_port);
    // The reverse: a second review open reuses the waiting review and leaves the serve alone.
    let (_, again) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(again["session"]["id"], review["session"]["id"]);
    assert!(
        markview_port_open(serve_port),
        "a review open must not stop a live serve session"
    );
    tools.set("verdict", "approved");
    wait_for_state("the verdict", Duration::from_secs(15), || {
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == review["session"]["id"] && s["verdict"]["outcome"] == "approved")
    });
    stop_markview(&h, &cookie, serve["session"]["id"].as_str().unwrap());
}

#[test]
fn synthetic_markview_a_failed_stop_keeps_the_record_and_retries() {
    use std::os::unix::fs::PermissionsExt;
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    // A `ps` stub that fails while a control file exists and otherwise runs the real one.
    let ps = tools.dir.path().join("ps");
    std::fs::write(
        &ps,
        format!(
            "#!/bin/sh\n[ -e '{0}/psfail' ] && exit 3\nexec /bin/ps \"$@\"\n",
            tools.dir.path().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ps, std::fs::Permissions::from_mode(0o755)).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("DROVER_PS_BIN", ps.to_str().unwrap()),
            ("DROVER_MARKVIEW_IDLE_SECS", "1"),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (status, opened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{opened}");
    let port = opened["session"]["port"].as_u64().unwrap();
    tools.set("psfail", "");
    std::thread::sleep(Duration::from_secs(12));
    assert!(
        markview_port_open(port),
        "the idle sweep cannot verify, so it must not forget the process"
    );
    assert_eq!(
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .map_or(0, Vec::len),
        1
    );
    std::fs::remove_file(tools.dir.path().join("psfail")).unwrap();
    wait_for_state("the retry to stop it", Duration::from_secs(20), || {
        !markview_port_open(port)
            && markview_data(&h, &cookie)["sessions"]
                .as_array()
                .is_none_or(|s| s.is_empty())
    });
}

#[test]
fn synthetic_markview_refuses_a_root_holding_an_aliased_token_file() {
    use std::os::unix::fs::PermissionsExt;
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let base = std::fs::canonicalize(work.path()).unwrap();
    let docs = base.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    std::fs::write(docs.join("tokens.json"), "{}").unwrap();
    std::fs::set_permissions(
        docs.join("tokens.json"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    std::os::unix::fs::symlink(&docs, base.join("alias")).unwrap();
    let alias_tokens = base.join("alias/tokens.json");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("DROVER_GITHUB_TOKENS_FILE", alias_tokens.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (status, refused) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("Choose a narrower folder"),
        "{refused}"
    );
}

/// Owner prompts to a remote run, over the existing PROTOCOL 5 `prompt_run`.
/// The queue is seeded into the hub's state file, which the hub resumes, so
/// these tests exercise delivery rather than the enqueue route. All of it is
/// synthetic: a real spoke process, a fake SSH relay and a fake Herdr.
mod remote_owner_prompts {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;

    fn op(dir: &std::path::Path, request: serde_json::Value) -> serde_json::Value {
        let mut stream = UnixStream::connect(hub_socket(dir)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        writeln!(stream, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        json(&line)
    }

    struct Rig {
        r: Remote,
        run: String,
        capture: std::path::PathBuf,
        hold: std::path::PathBuf,
    }
    impl Rig {
        fn hub_dir(&self) -> std::path::PathBuf {
            self.r._dir.path().join("hub")
        }
        fn hub_env(&self) -> Vec<(&str, String)> {
            vec![
                ("FAKE_SSH_DOWN", self.r.down.to_str().unwrap().into()),
                ("FAKE_SSH_PIDFILE", self.r.pids.to_str().unwrap().into()),
                ("FAKE_SSH_PROMPT_HOLD", self.hold.to_str().unwrap().into()),
            ]
        }
        fn panes(&self, terminal: &str, pane: &str, status: &str) {
            write_pane_snapshot(
                &self.r.panes,
                serde_json::json!({"result":{"panes":[{"pane_id":pane,"terminal_id":terminal,"workspace_id":"w1","tab_id":"w1:t9","agent_status":status,"agent":"claude","agent_session":"sess-r","cwd":"/work"}]}}).to_string(),
            )
            .unwrap();
        }
        /// Restart the hub with `prompts` (request ID, text) queued for the run.
        fn restart_with_queue(&mut self, prompts: &[(&str, &str)]) {
            self.r.hub.child.kill().unwrap();
            self.r.hub.child.wait().unwrap();
            let path = state_file(&self.hub_dir());
            let mut state = json(&std::fs::read_to_string(&path).unwrap());
            let now = 1_000u64;
            state["deliveries"] = prompts
                .iter()
                .map(|(id, text)| {
                    serde_json::json!({
                        "request_id": id, "run_id": self.run, "origin": "owner",
                        "state": "queued", "content": text, "content_hash": "seed",
                        "salt": "seed", "created_ms": now, "updated_ms": now,
                        "detail": "Queued until the run is verified idle"
                    })
                })
                .collect();
            std::fs::write(&path, state.to_string()).unwrap();
            let env = self.hub_env();
            let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            self.r.hub = start_remote_hub(&self.hub_dir(), &self.r.spoke, &env);
            self.r.cookie = login(&self.r.hub);
            wait_host(&self.r.hub, &self.r.cookie, "the host to connect", |h| {
                h["state"] == "connected"
            });
        }
        fn records(&self) -> Vec<serde_json::Value> {
            op(
                &self.hub_dir(),
                serde_json::json!({"op":"owner_prompts","run_id":self.run}),
            )["owner_prompts"]
                .as_array()
                .unwrap()
                .clone()
        }
        fn states(&self) -> Vec<String> {
            self.records()
                .iter()
                .map(|p| {
                    format!(
                        "{}:{}",
                        p["request_id"].as_str().unwrap(),
                        p["state"].as_str().unwrap()
                    )
                })
                .collect()
        }
        fn wait_states(&self, want: &[&str]) {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let got = self.states();
                if got == want {
                    return;
                }
                assert!(Instant::now() < deadline, "wanted {want:?}, got {got:?}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        fn detail(&self, index: usize) -> String {
            self.records()[index]["detail"].as_str().unwrap().into()
        }
        fn sends(&self) -> usize {
            count(&self.r.spoke_log, "agent prompt")
        }
        fn journal(&self) -> serde_json::Value {
            json(&std::fs::read_to_string(self.r._dir.path().join("spoke/journal.json")).unwrap())
        }
        fn link_down(&self) {
            std::fs::write(&self.r.down, "").unwrap();
            cut_relays(&self.r.pids);
        }
        /// For a short while, nothing is sent and the states do not change.
        fn stays(&self, want: &[&str], sends: usize) {
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until {
                assert_eq!(self.states(), want);
                assert_eq!(self.sends(), sends, "an unexpected prompt was typed");
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }

    /// A running remote run on a connected spoke, busy until a test says so.
    fn rig() -> Rig {
        let capture_dir = tempfile::tempdir().unwrap();
        let capture = capture_dir.path().join("typed");
        let capture_path = capture.to_str().unwrap().to_string();
        let r = remote(&[("FAKE_HERDR_PROMPT_CAPTURE", &capture_path)]);
        // Keep the capture directory alive as long as the rig.
        std::mem::forget(capture_dir);
        wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
            h["state"] == "connected"
        });
        let mut rig = Rig {
            hold: r._dir.path().join("hold-prompt"),
            run: String::new(),
            capture,
            r,
        };
        rig.panes("term_new", "w1:p9", "working");
        let ws = workstream(&rig.r.hub, &rig.r.cookie);
        let (st, v) = remote_launch(&rig.r.hub, &rig.r.cookie, &ws, "/tmp");
        assert_eq!(st, 200, "{v}");
        rig.run = v["run"]["id"].as_str().unwrap().to_string();
        wait_until("the run to be pinned and verified", || {
            let run = run_view(&rig.r.hub, &rig.r.cookie, &rig.run);
            run["status"] == "running"
                && run["verification"]["state"] == "verified"
                && run["agent_session"].is_string()
        });
        rig
    }

    #[test]
    fn a_queued_prompt_is_sent_once_through_the_spoke_journal_and_never_again() {
        let mut rig = rig();
        rig.restart_with_queue(&[("req-1", "first remote prompt"), ("req-2", "second")]);
        // Busy, so it waits and nothing is typed.
        rig.stays(&["req-1:queued", "req-2:queued"], 0);
        rig.panes("term_new", "w1:p9", "idle");
        rig.wait_states(&["req-1:submitted", "req-2:queued"]);
        assert_eq!(rig.sends(), 1);
        assert_eq!(
            std::fs::read_to_string(&rig.capture).unwrap(),
            "first remote prompt"
        );
        // The spoke journalled the key, and `Outcome` reports its result.
        let journal = rig.journal();
        assert_eq!(journal["owner-prompt:req-1"]["reply"]["ok"], true);
        assert!(journal.get("owner-prompt:req-2").is_none(), "{journal}");
        let outcome = spoke_rpc(
            &rig.r.spoke,
            serde_json::json!({"op":"outcome","request_id":"owner-prompt:req-1"}),
        );
        assert_eq!(outcome["data"]["found"], true, "{outcome}");
        assert_eq!(outcome["data"]["reply"]["ok"], true, "{outcome}");
        // The second waits behind the first until a turn is seen.
        rig.stays(&["req-1:submitted", "req-2:queued"], 1);
        rig.panes("term_new", "w1:p9", "working");
        rig.wait_states(&["req-1:delivered", "req-2:queued"]);
        // A restart keeps the records and types nothing twice.
        rig.restart_keep();
        rig.stays(&["req-1:delivered", "req-2:queued"], 1);
        // Neither the spoke journal nor the hub ledger carries a body.
        let journal =
            std::fs::read_to_string(rig.r._dir.path().join("spoke/journal.json")).unwrap();
        assert!(!journal.contains("first remote prompt"));
        let ledger = std::fs::read_to_string(ledger_file(&rig.hub_dir())).unwrap_or_default();
        assert!(!ledger.contains("first remote prompt"));
    }

    #[test]
    fn a_disconnected_spoke_holds_the_queue_and_the_head_reverifies_on_reconnect() {
        let mut rig = rig();
        rig.restart_with_queue(&[("req-1", "first"), ("req-2", "second")]);
        rig.panes("term_new", "w1:p9", "idle");
        rig.link_down();
        wait_host(&rig.r.hub, &rig.r.cookie, "the host to go offline", |h| {
            h["state"] == "unreachable"
        });
        // The run is idle on the host, but the host is offline: held, not sent.
        wait_until("the named offline reason", || {
            rig.detail(0).contains("Host offline")
        });
        rig.stays(&["req-1:queued", "req-2:queued"], 0);
        // While away, the pane is replaced under the same pane ID.
        rig.panes("term_other", "w1:p9", "idle");
        std::fs::remove_file(&rig.r.down).unwrap();
        wait_host(&rig.r.hub, &rig.r.cookie, "the host to reconnect", |h| {
            h["state"] == "connected"
        });
        // The head reverifies terminal identity and refuses the replacement.
        wait_until("the head to name the mismatch", || {
            !rig.detail(0).contains("Host offline")
        });
        rig.stays(&["req-1:queued", "req-2:queued"], 0);
        // Put the recorded terminal back: now it is verified and proceeds, once.
        rig.panes("term_new", "w1:p9", "idle");
        rig.wait_states(&["req-1:submitted", "req-2:queued"]);
        assert_eq!(rig.sends(), 1);
        assert_eq!(std::fs::read_to_string(&rig.capture).unwrap(), "first");
    }

    #[test]
    fn a_target_replaced_on_a_remote_cell_never_receives_the_prompt() {
        let mut rig = rig();
        rig.restart_with_queue(&[("req-1", "must not land elsewhere")]);
        // Same pane ID, different terminal.
        rig.panes("term_other", "w1:p9", "idle");
        rig.stays(&["req-1:queued"], 0);
        assert!(rig.detail(0).contains("unverified") || rig.detail(0).contains("Target"));
        // The recorded pane is gone and another pane holds an idle agent.
        rig.panes("term_new", "w1:p10", "idle");
        rig.stays(&["req-1:queued"], 0);
        assert!(!rig.capture.exists(), "text was typed into another pane");
    }

    #[test]
    fn a_lost_acknowledgment_with_the_spoke_unreachable_is_unknown_and_never_resent() {
        let mut rig = rig();
        std::fs::write(&rig.hold, "hold the successful reply").unwrap();
        rig.restart_with_queue(&[("req-1", "first"), ("req-2", "second")]);
        rig.panes("term_new", "w1:p9", "idle");
        wait_until("the successful reply to be held", || {
            rig.hold.with_extension("observed").exists()
        });
        assert_eq!(rig.sends(), 1);
        // The reply is lost and the link stays down, so the hub cannot ask.
        rig.link_down();
        std::fs::remove_file(&rig.hold).unwrap();
        rig.wait_states(&["req-1:unknown", "req-2:queued"]);
        std::fs::remove_file(&rig.r.down).unwrap();
        wait_host(&rig.r.hub, &rig.r.cookie, "the host to reconnect", |h| {
            h["state"] == "connected"
        });
        // Not sent again, and the second prompt waits behind the uncertain head.
        rig.stays(&["req-1:unknown", "req-2:queued"], 1);
        rig.restart_keep();
        rig.stays(&["req-1:unknown", "req-2:queued"], 1);
    }

    #[test]
    fn a_lost_acknowledgment_is_settled_from_the_spoke_journal_when_it_can_be_read() {
        let mut rig = rig();
        std::fs::write(&rig.hold, "hold the successful reply").unwrap();
        rig.restart_with_queue(&[("req-1", "first")]);
        rig.panes("term_new", "w1:p9", "idle");
        wait_until("the successful reply to be held", || {
            rig.hold.with_extension("observed").exists()
        });
        // Cut only this connection; the host reconnects at once and is asked.
        cut_relays(&rig.r.pids);
        std::fs::remove_file(&rig.hold).unwrap();
        rig.wait_states(&["req-1:submitted"]);
        assert!(
            rig.detail(0).contains("spoke recorded"),
            "{}",
            rig.detail(0)
        );
        rig.stays(&["req-1:submitted"], 1);
    }

    impl Rig {
        fn route_post(&self, id: &str, text: &str) -> (u16, serde_json::Value) {
            post(
                &self.r.hub,
                &self.r.cookie,
                &format!("/api/runs/{}/owner-prompts", self.run),
                &serde_json::json!({"request_id":id,"content":text}).to_string(),
            )
        }
    }

    #[test]
    fn the_owner_route_queues_for_a_remote_run_and_delivers_through_the_spoke_once() {
        let rig = rig();
        // Busy: accepted and queued, nothing typed.
        let (st, v) = rig.route_post("req-1", "routed remote prompt");
        assert_eq!(st, 200, "{v}");
        rig.wait_states(&["req-1:queued"]);
        let (st, _) = rig.route_post("req-2", "second");
        assert_eq!(st, 200);
        // A repeat of the same request ID returns the record and queues nothing.
        let (st, v) = rig.route_post("req-1", "routed remote prompt");
        assert_eq!(st, 200, "{v}");
        rig.wait_states(&["req-1:queued", "req-2:queued"]);
        rig.stays(&["req-1:queued", "req-2:queued"], 0);
        rig.panes("term_new", "w1:p9", "idle");
        rig.wait_states(&["req-1:submitted", "req-2:queued"]);
        assert_eq!(rig.sends(), 1);
        assert_eq!(
            std::fs::read_to_string(&rig.capture).unwrap(),
            "routed remote prompt"
        );
        assert_eq!(rig.journal()["owner-prompt:req-1"]["reply"]["ok"], true);
        let (st, _) = rig.route_post("req-1", "routed remote prompt");
        assert_eq!(st, 200);
        rig.stays(&["req-1:submitted", "req-2:queued"], 1);
    }

    #[test]
    fn an_offline_remote_run_refuses_a_new_prompt_with_the_host_offline_reason() {
        let rig = rig();
        let (st, _) = rig.route_post("req-1", "queued while online");
        assert_eq!(st, 200);
        rig.link_down();
        wait_host(&rig.r.hub, &rig.r.cookie, "the host to go offline", |h| {
            h["state"] == "unreachable"
        });
        // Already queued stays held with the named reason.
        wait_until("the named offline reason", || {
            rig.detail(0).contains("Host offline")
        });
        // A new prompt is refused at the gate, naming the same reason.
        let (st, v) = rig.route_post("req-2", "while offline");
        assert_ne!(st, 200, "{v}");
        assert!(v["error"].as_str().unwrap().contains("Host offline"), "{v}");
        rig.stays(&["req-1:queued"], 0);
    }

    impl Rig {
        /// Restart the hub without changing its queue.
        fn restart_keep(&mut self) {
            self.r.hub.child.kill().unwrap();
            self.r.hub.child.wait().unwrap();
            let env = self.hub_env();
            let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            self.r.hub = start_remote_hub(&self.hub_dir(), &self.r.spoke, &env);
            self.r.cookie = login(&self.r.hub);
            wait_host(&self.r.hub, &self.r.cookie, "the host to connect", |h| {
                h["state"] == "connected"
            });
        }
    }
}

#[test]
fn batch_preview_returns_single_ticket_rows_claims_nothing_and_rederives_each_row() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "original");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let batch = |tickets: serde_json::Value, options: serde_json::Value| {
        post(
            &h,
            &c,
            "/api/source-launches/batch-preview",
            &serde_json::json!({"map_id":map,"tickets":tickets,"options":options}).to_string(),
        )
    };
    // Unsorted input comes back ascending; ineligible rows show their reason.
    let (status, v) = batch(
        serde_json::json!([{"ticket":2,"prompt":"Two only"},{"ticket":4},{"ticket":1},{"ticket":3}]),
        serde_json::json!({}),
    );
    assert_eq!(status, 200, "{v}");
    let rows = v["batch_preview"]["rows"].as_array().unwrap();
    let numbers: Vec<_> = rows.iter().map(|r| r["ticket"].as_u64().unwrap()).collect();
    assert_eq!(numbers, [1, 2, 3, 4]);
    assert_eq!(rows[0]["preview"]["request"]["ticket"], 1);
    assert!(rows[0]["preview"]["options"]["prompt"].is_null());
    assert_eq!(rows[1]["preview"]["options"]["prompt"], "Two only");
    assert!(rows[2]["preview"].is_null());
    assert!(rows[2]["error"].as_str().unwrap().contains("not eligible"));
    assert!(rows[3]["error"].as_str().unwrap().contains("not eligible"));
    assert!(rows[0]["ticket_digest"].as_str().unwrap().len() > 4);
    assert!(v["batch_preview"]["hosts"]["local"]["live"].is_number());
    // The row is an ordinary single-ticket preview.
    let mut single = map_preview(&h, &c, &map, 1);
    single["source"]["revision"] = rows[0]["preview"]["source"]["revision"].clone();
    assert_eq!(single, rows[0]["preview"]);
    // Previewing claims nothing.
    assert!(
        std::fs::read_to_string(root.path().join("issues/01-ticket.md"))
            .unwrap()
            .contains("Status: open")
    );
    assert_eq!(
        get(&h, &c, "/api/run-summaries/v1")["runs"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    // Bounds: empty, nine rows, duplicates and no select-all.
    for bad in [
        serde_json::json!([]),
        serde_json::json!((1..=9)
            .map(|n| serde_json::json!({"ticket":n}))
            .collect::<Vec<_>>()),
        serde_json::json!([{"ticket":1},{"ticket":1}]),
    ] {
        let (status, v) = batch(bad, serde_json::json!({}));
        assert_eq!(status, 400, "{v}");
    }
    // A sibling changing (a claim does the same) moves the whole-map revision, so
    // row 2's preview is stale to a plain launch but still its own row.
    let row2 = rows[1]["preview"].clone();
    let digest2 = rows[1]["ticket_digest"].clone();
    let ticket1 = root.path().join("issues/01-ticket.md");
    let text = std::fs::read_to_string(&ticket1).unwrap();
    std::fs::write(&ticket1, format!("{text}\nA sibling edit.\n")).unwrap();
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches",
        &serde_json::json!({"request_id":"batch-x-02","expected":row2}).to_string(),
    );
    assert_eq!(status, 400, "a stale whole-map revision cannot launch: {v}");

    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/batch-row",
        &serde_json::json!({"expected":row2,"ticket_digest":digest2}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    let fresh = v["source_preview"].clone();
    assert_ne!(fresh["source"]["revision"], row2["source"]["revision"]);
    assert_eq!(fresh["options"]["prompt"], "Two only");
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches",
        &serde_json::json!({"request_id":"batch-x-02","expected":fresh}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
    // A changed ticket, changed settings or taken claim is "changed since preview".
    let (_, v) = batch(serde_json::json!([{"ticket":5}]), serde_json::json!({}));
    let row5 = v["batch_preview"]["rows"][0].clone();
    assert!(row5["preview"].is_object(), "{v}");
    let mut changed = row5["preview"].clone();
    changed["options"]["prompt"] = "tampered".into();
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/batch-row",
        &serde_json::json!({"expected":changed,"ticket_digest":row5["ticket_digest"]}).to_string(),
    );
    assert_eq!(status, 400, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("changed since preview"),
        "{v}"
    );
    let ticket5 = root.path().join("issues/05-ticket.md");
    let text = std::fs::read_to_string(&ticket5).unwrap();
    std::fs::write(&ticket5, format!("{text}\nAn owner edit.\n")).unwrap();
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/batch-row",
        &serde_json::json!({"expected":row5["preview"],"ticket_digest":row5["ticket_digest"]})
            .to_string(),
    );
    assert_eq!(status, 400, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("changed since preview"),
        "{v}"
    );
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/batch-row",
        &serde_json::json!({"expected":rows[0]["preview"],"ticket_digest":rows[0]["ticket_digest"]}).to_string(),
    );
    assert_eq!(status, 400, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("changed since preview"),
        "{v}"
    );
}

#[test]
fn batch_bodies_refuse_unknown_fields_and_digest_alone_marks_a_row_changed() {
    let root = tempfile::tempdir().unwrap();
    planning_fixture(root.path());
    let state = tempfile::tempdir().unwrap();
    let h = start(state.path(), "original");
    let c = login(&h);
    let (p, w) = planning_project(&h, &c, root.path(), "local");
    let map = register_synthetic_map(&h, &c, &p, &w, "local");
    let batch = |body: serde_json::Value| {
        post(
            &h,
            &c,
            "/api/source-launches/batch-preview",
            &body.to_string(),
        )
    };
    for (body, field) in [
        (
            serde_json::json!({"map_id":map,"tickets":[{"ticket":1,"model":"x"}]}),
            "model",
        ),
        (
            serde_json::json!({"map_id":map,"tickets":[{"ticket":1,"workstream_id":"w2"}]}),
            "workstream_id",
        ),
        (
            serde_json::json!({"map_id":map,"tickets":[{"ticket":1}],"extra":1}),
            "extra",
        ),
    ] {
        let (status, v) = batch(body);
        assert_eq!(status, 400, "{v}");
        assert!(v.to_string().contains(field), "{field}: {v}");
    }
    let (status, v) =
        batch(serde_json::json!({"map_id":map,"tickets":[{"ticket":1},{"ticket":2}]}));
    assert_eq!(status, 200, "{v}");
    let rows = v["batch_preview"]["rows"].clone();
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/batch-row",
        &serde_json::json!({"expected":rows[0]["preview"],"ticket_digest":rows[0]["ticket_digest"],"extra":1}).to_string(),
    );
    assert_eq!(status, 400, "{v}");
    assert!(v.to_string().contains("extra"), "{v}");
    // Everything else equal; only the digest differs.
    for digest in [serde_json::json!("0000"), rows[1]["ticket_digest"].clone()] {
        let (status, v) = post(
            &h,
            &c,
            "/api/source-launches/batch-row",
            &serde_json::json!({"expected":rows[0]["preview"],"ticket_digest":digest}).to_string(),
        );
        assert_eq!(status, 400, "{v}");
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains("changed since preview"),
            "{v}"
        );
    }
    let (status, v) = post(
        &h,
        &c,
        "/api/source-launches/batch-row",
        &serde_json::json!({"expected":rows[0]["preview"],"ticket_digest":rows[0]["ticket_digest"]}).to_string(),
    );
    assert_eq!(status, 200, "{v}");
}

// ---- Herdr workspaces owned per project and workstream (synthetic fixture) ----

fn named_workstream(h: &Hub, cookie: &str, project: &str, workstream: &str) -> String {
    let (status, created) = post(
        h,
        cookie,
        "/api/projects",
        &serde_json::json!({ "name": project }).to_string(),
    );
    assert_eq!(status, 200, "{created}");
    let pid = created["project"]["id"].as_str().unwrap().to_string();
    let (status, created) = post(
        h,
        cookie,
        &format!("/api/projects/{pid}/workstreams"),
        &serde_json::json!({ "name": workstream }).to_string(),
    );
    assert_eq!(status, 200, "{created}");
    created["workstream"]["id"].as_str().unwrap().to_string()
}

fn fake_workspaces_path(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("fake-herdr-workspaces.json")
}

fn fake_workspaces(dir: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(fake_workspaces_path(dir))
        .map(|text| serde_json::from_str(&text).unwrap())
        .unwrap_or_default()
}

fn set_fake_workspaces(dir: &std::path::Path, workspaces: &[serde_json::Value]) {
    std::fs::write(
        fake_workspaces_path(dir),
        serde_json::to_vec(workspaces).unwrap(),
    )
    .unwrap();
}

fn marker_of(label: &str) -> String {
    let start = label.find("[drover:").expect("label has a marker");
    label[start..].to_string()
}

fn state_json(dir: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(state_file(dir)).unwrap()).unwrap()
}

fn stop(mut h: Hub) {
    h.child.kill().unwrap();
    h.child.wait().unwrap();
}

#[test]
fn a_workstream_gets_one_owned_workspace_that_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let env = [("FAKE_HERDR_LOG", log.to_str().unwrap())];
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(first["run"]["status"], "running", "{first}");
    let (_, second) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(second["run"]["status"], "running", "{second}");
    assert_eq!(count(&log, "workspace create --cwd"), 1);
    assert_eq!(count(&log, "tab create --workspace w2 "), 2);
    let workspaces = fake_workspaces(dir.path());
    assert_eq!(workspaces.len(), 1, "{workspaces:?}");
    let label = workspaces[0]["label"].as_str().unwrap();
    assert!(label.starts_with("Alpha / Feature [drover:"), "{label}");
    let token = state_json(dir.path())["herdr_workspaces"][0]["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(label.ends_with(&format!("[drover:{token}]")), "{label}");
    assert!(state_json(dir.path())
        .get("herdr_workspace_intents")
        .is_none());
    stop(h);

    // The binding is persisted: a restarted hub reuses it without creating.
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let (_, third) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(third["run"]["status"], "running", "{third}");
    assert_eq!(count(&log, "workspace create --cwd"), 1);
    assert_eq!(count(&log, "tab create --workspace w2 "), 3);
}

#[test]
fn same_named_workstreams_in_different_projects_get_distinct_workspaces() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let one = named_workstream(&h, &cookie, "Alpha", "Shared name");
    let two = named_workstream(&h, &cookie, "Beta", "Shared name");
    let cwd = dir.path().to_str().unwrap();
    for ws in [&one, &two] {
        let (_, run) = launch(&h, &cookie, ws, cwd);
        assert_eq!(run["run"]["status"], "running", "{run}");
    }
    let state = state_json(dir.path());
    let bindings = state["herdr_workspaces"].as_array().unwrap();
    assert_eq!(bindings.len(), 2);
    assert_ne!(bindings[0]["workspace_id"], bindings[1]["workspace_id"]);
    assert_ne!(bindings[0]["token"], bindings[1]["token"]);
    assert_ne!(bindings[0]["project_id"], bindings[1]["project_id"]);
}

#[test]
fn concurrent_launches_reuse_one_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_WS_CREATE_DELAY", "0.5"),
        ],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let runs: Vec<_> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..3)
            .map(|_| {
                let worker = scope.spawn(|| launch(&h, &cookie, &ws, cwd));
                // Stagger inside the slow create so the launches overlap.
                std::thread::sleep(Duration::from_millis(100));
                worker
            })
            .collect();
        workers.into_iter().map(|w| w.join().unwrap()).collect()
    });
    for (_, run) in &runs {
        assert_eq!(run["run"]["status"], "running", "{run}");
    }
    assert_eq!(count(&log, "workspace create --cwd"), 1);
    assert_eq!(count(&log, "tab create --workspace w2 "), 3);
    assert_eq!(fake_workspaces(dir.path()).len(), 1);
}

#[test]
fn a_changed_authentication_context_still_refuses_the_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let host = format!("127.0.0.1:{}", h.port);
    let body = serde_json::json!({ "cwd": cwd }).to_string();
    let (status, _, preview) = req_raw(
        h.port,
        "POST",
        &format!("/api/workstreams/{ws}/runs"),
        &host,
        Some(&cookie),
        Some(&body),
    );
    assert_eq!(status, 400, "{preview}");
    let id = json(&preview)["confirmation_id"]
        .as_str()
        .expect("a preview carries its confirmation")
        .to_string();
    // The checkout gains project settings after the preview: the execution
    // context the owner saw is no longer the one a launch would run in.
    std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
    std::fs::write(dir.path().join(".claude/settings.json"), "{}").unwrap();
    let confirm = serde_json::json!({ "confirmation_id": id }).to_string();
    let (_, _, refused) = req_raw(
        h.port,
        "POST",
        "/api/authentication/confirm",
        &host,
        Some(&cookie),
        Some(&confirm),
    );
    let refused = json(&refused);
    assert_eq!(refused["result"]["ok"], false, "{refused}");
    let message = refused["result"]["error"].as_str().unwrap_or_default();
    assert!(
        message.contains("Authentication or execution context changed")
            && message.contains("Nothing launched"),
        "{refused}"
    );
    assert_eq!(count(&log, "tab create"), 0);
    assert_eq!(count(&log, "workspace create --cwd"), 0);
}

#[test]
fn a_present_workspace_with_a_different_marker_is_refused_not_adopted() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(first["run"]["status"], "running", "{first}");
    let pinned_pane = first["run"]["pane_id"].clone();
    // The owner relabels it, or Herdr reuses its ID for something unrelated.
    let mut workspaces = fake_workspaces(dir.path());
    workspaces[0]["label"] = "Somebody else's workspace".into();
    workspaces.push(serde_json::json!({"workspace_id": "w9", "label": "Other [drover:other]"}));
    set_fake_workspaces(dir.path(), &workspaces);
    let (_, refused) = launch(&h, &cookie, &ws, cwd);
    let run = &refused["run"];
    assert_eq!(run["status"], "failed", "{run}");
    let detail = run_view(&h, &cookie, run["id"].as_str().unwrap())["detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        detail.contains("no longer carries Drover's marker"),
        "{detail}"
    );
    assert!(detail.contains("will not adopt"), "{detail}");
    assert_eq!(count(&log, "workspace create --cwd"), 1, "never recreated");
    assert_eq!(count(&log, "tab create"), 1, "no tab in any workspace");
    assert_eq!(fake_workspaces(dir.path()).len(), 2, "nothing was created");
    let after = run_view(&h, &cookie, first["run"]["id"].as_str().unwrap());
    assert_eq!(
        after["pane_id"], pinned_pane,
        "the existing run stays pinned"
    );
}

#[test]
fn a_deleted_workspace_is_recreated_rebound_and_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(first["run"]["status"], "running", "{first}");
    let before = state_json(dir.path())["herdr_workspaces"][0].clone();
    // The owner closed the workspace in Herdr.
    set_fake_workspaces(dir.path(), &[]);
    let (_, second) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(second["run"]["status"], "running", "{second}");
    assert_eq!(count(&log, "workspace create --cwd"), 2);
    let after = state_json(dir.path())["herdr_workspaces"][0].clone();
    assert_ne!(after["token"], before["token"], "a new marker is minted");
    assert_eq!(
        fake_workspaces(dir.path())[0]["workspace_id"],
        after["workspace_id"]
    );
    wait_until("workspace_recreated ledger entry", || {
        std::fs::read_to_string(ledger_file(dir.path()))
            .unwrap_or_default()
            .contains("workspace_recreated")
    });
    let after_first = run_view(&h, &cookie, first["run"]["id"].as_str().unwrap());
    assert_eq!(after_first["pane_id"], first["run"]["pane_id"]);
    assert_eq!(count(&log, "tab close"), 0, "Drover never closes anything");
}

#[test]
fn a_lost_create_reply_is_matched_by_marker_and_never_retried() {
    for mode in ["lost", "signal"] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let h = start_with(
            dir.path(),
            "demo",
            &[
                ("FAKE_HERDR_LOG", log.to_str().unwrap()),
                ("FAKE_HERDR_WS_CREATE", mode),
            ],
        );
        let cookie = login(&h);
        let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
        let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
        assert_eq!(run["run"]["status"], "running", "{mode}: {run}");
        assert_eq!(count(&log, "workspace create --cwd"), 1, "{mode}");
        assert_eq!(fake_workspaces(dir.path()).len(), 1, "{mode}");
        let state = state_json(dir.path());
        assert_eq!(
            state["herdr_workspaces"][0]["workspace_id"],
            fake_workspaces(dir.path())[0]["workspace_id"]
        );
        assert!(state.get("herdr_workspace_intents").is_none(), "{mode}");
    }
}

#[test]
fn a_journalled_create_is_found_by_its_marker_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let env = [("FAKE_HERDR_LOG", log.to_str().unwrap())];
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    stop(h);
    // The hub died after journalling and after Herdr created the workspace.
    let mut state = state_json(dir.path());
    let project_id = first_project_id(dir.path());
    state["herdr_workspace_intents"] = serde_json::json!([{
        "project_id": project_id,
        "workstream_id": ws,
        "host": "local",
        "target": {"backend": "tui", "session": "demo", "socket": null, "machine": null},
        "request_id": "workspace_test",
        "token": "journalled-token",
        "started_ms": 1,
        "outcome_unknown": true
    }]);
    std::fs::write(state_file(dir.path()), serde_json::to_vec(&state).unwrap()).unwrap();
    set_fake_workspaces(
        dir.path(),
        &[
            serde_json::json!({"workspace_id": "w5", "label": "Alpha / Feature [drover:journalled-token]"}),
        ],
    );
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "running", "{run}");
    assert_eq!(
        count(&log, "workspace create --cwd"),
        0,
        "matched, not retried"
    );
    assert_eq!(count(&log, "tab create --workspace w5 "), 1);
    let state = state_json(dir.path());
    assert_eq!(state["herdr_workspaces"][0]["workspace_id"], "w5");
    assert!(state.get("herdr_workspace_intents").is_none());
}

#[test]
fn an_unmatched_unknown_create_is_not_retried_until_it_settles() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let env = [("FAKE_HERDR_LOG", log.to_str().unwrap())];
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    stop(h);
    let mut state = state_json(dir.path());
    let project_id = first_project_id(dir.path());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    state["herdr_workspace_intents"] = serde_json::json!([{
        "project_id": project_id,
        "workstream_id": ws,
        "host": "local",
        "target": {"backend": "tui", "session": "demo", "socket": null, "machine": null},
        "request_id": "workspace_in_flight",
        "token": "not-in-herdr",
        "started_ms": now,
        "outcome_unknown": true
    }]);
    std::fs::write(state_file(dir.path()), serde_json::to_vec(&state).unwrap()).unwrap();
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "failed", "{run}");
    let detail = run_view(&h, &cookie, run["run"]["id"].as_str().unwrap())["detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(detail.contains("unknown outcome"), "{detail}");
    assert_eq!(count(&log, "workspace create --cwd"), 0);
    assert_eq!(count(&log, "tab create"), 0);
}

#[test]
fn a_refused_workspace_create_fails_the_launch_before_any_tab() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_WS_CREATE", "fail"),
        ],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "failed", "{run}");
    let detail = run_view(&h, &cookie, run["run"]["id"].as_str().unwrap())["detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        detail.contains("could not create the workspace"),
        "{detail}"
    );
    assert_eq!(count(&log, "tab create"), 0);
    assert!(state_json(dir.path())
        .get("herdr_workspace_intents")
        .is_none());
}

#[test]
fn missing_workspace_capability_is_a_named_refusal_without_a_fallback() {
    {
        let (name, env) = ("no workspace command", ("FAKE_HERDR_NO_WORKSPACE_API", "1"));
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let h = start_with(
            dir.path(),
            "demo",
            &[("FAKE_HERDR_LOG", log.to_str().unwrap()), env],
        );
        let cookie = login(&h);
        let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
        let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
        assert_eq!(run["run"]["status"], "failed", "{name}: {run}");
        let detail = run_view(&h, &cookie, run["run"]["id"].as_str().unwrap())["detail"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            detail.contains("Workspace grouping is unavailable")
                && detail.contains("Herdr 0.9.5 or newer"),
            "{name}: {detail}"
        );
        assert_eq!(
            count(&log, "tab create"),
            0,
            "{name}: no fallback workspace"
        );
    }
}

#[test]
fn a_changed_herdr_target_binds_a_separate_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let env = [("FAKE_HERDR_ALLOW_SESSION", "other")];
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(first["run"]["status"], "running", "{first}");
    stop(h);
    let h = start_with(dir.path(), "other", &env);
    let cookie = login(&h);
    let (_, second) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(second["run"]["status"], "running", "{second}");
    let state = state_json(dir.path());
    let bindings = state["herdr_workspaces"].as_array().unwrap();
    assert_eq!(bindings.len(), 2, "one binding per exact Herdr target");
    assert_eq!(bindings[0]["target"]["session"], "demo");
    assert_eq!(bindings[1]["target"]["session"], "other");
    assert_ne!(bindings[0]["token"], bindings[1]["token"]);
}

#[test]
fn renames_are_not_pushed_and_do_not_change_the_binding() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(first["run"]["status"], "running", "{first}");
    let label_before = fake_workspaces(dir.path())[0]["label"].clone();
    let (status, renamed) = post(
        &h,
        &cookie,
        &format!("/api/workstreams/{ws}/edit"),
        r#"{"name":"Renamed feature","slug":"renamed-feature"}"#,
    );
    assert_eq!(status, 200, "{renamed}");
    let (_, second) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(second["run"]["status"], "running", "{second}");
    assert_eq!(count(&log, "workspace create --cwd"), 1);
    assert_eq!(count(&log, "workspace rename"), 0);
    assert_eq!(fake_workspaces(dir.path())[0]["label"], label_before);
    assert!(marker_of(label_before.as_str().unwrap()).starts_with("[drover:"));
}

// ---- Herdr workspace create journal, cycle 1 ----

fn seed_workspace_intent(
    dir: &std::path::Path,
    workstream: &str,
    token: &str,
    started_ms: u64,
    outcome_unknown: bool,
) {
    let mut state = state_json(dir);
    let (registry, _) = drover::registry::load(&registry_file(dir))
        .unwrap()
        .unwrap();
    let project_id = serde_json::json!(registry.projects[0].id);
    state["herdr_workspace_intents"] = serde_json::json!([{
        "project_id": project_id,
        "workstream_id": workstream,
        "host": "local",
        "target": {"backend": "tui", "session": "demo", "socket": null, "machine": null},
        "request_id": "workspace_seeded",
        "token": token,
        "started_ms": started_ms,
        "outcome_unknown": outcome_unknown
    }]);
    std::fs::write(state_file(dir), serde_json::to_vec(&state).unwrap()).unwrap();
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn run_detail(h: &Hub, cookie: &str, run: &serde_json::Value) -> String {
    run_view(h, cookie, run["run"]["id"].as_str().unwrap())["detail"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn a_journal_entry_never_marked_unknown_still_blocks_a_second_create() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let env = [("FAKE_HERDR_LOG", log.to_str().unwrap())];
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    stop(h);
    // The hub died after journalling and before it recorded any outcome.
    seed_workspace_intent(dir.path(), &ws, "first-token", now_millis(), false);
    let h = start_with(dir.path(), "demo", &env);
    let cookie = login(&h);
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "failed", "{run}");
    assert!(run_detail(&h, &cookie, &run).contains("unknown outcome"));
    assert_eq!(count(&log, "workspace create --cwd"), 0, "no second create");
    let state = state_json(dir.path());
    assert_eq!(
        state["herdr_workspace_intents"][0]["token"], "first-token",
        "the unresolved token is never overwritten"
    );
    // Once Herdr shows its marker the same entry binds, with no create.
    set_fake_workspaces(
        dir.path(),
        &[
            serde_json::json!({"workspace_id": "w4", "label": "Alpha / Feature [drover:first-token]"}),
        ],
    );
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "running", "{run}");
    assert_eq!(count(&log, "workspace create --cwd"), 0);
    assert_eq!(
        state_json(dir.path())["herdr_workspaces"][0]["workspace_id"],
        "w4"
    );
}

#[test]
fn an_old_unmatched_journal_entry_allows_a_fresh_token_after_the_settle_window() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    stop(h);
    seed_workspace_intent(dir.path(), &ws, "stale-token", 1, false);
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "running", "{run}");
    let state = state_json(dir.path());
    assert_ne!(state["herdr_workspaces"][0]["token"], "stale-token");
    assert!(state.get("herdr_workspace_intents").is_none());
}

#[test]
fn an_unrecognised_create_error_is_unknown_and_matched_by_marker() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_WS_CREATE", "error_after"),
        ],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "running", "{run}");
    assert_eq!(count(&log, "workspace create --cwd"), 1);
    assert_eq!(fake_workspaces(dir.path()).len(), 1, "no duplicate");
    assert_eq!(
        state_json(dir.path())["herdr_workspaces"][0]["workspace_id"],
        fake_workspaces(dir.path())[0]["workspace_id"]
    );
}

#[test]
fn an_unrecognised_create_error_with_no_workspace_keeps_the_journal() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_WS_CREATE", "error_nothing"),
        ],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let cwd = dir.path().to_str().unwrap();
    let (_, first) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(first["run"]["status"], "failed", "{first}");
    assert!(run_detail(&h, &cookie, &first).contains("unknown outcome"));
    let token = state_json(dir.path())["herdr_workspace_intents"][0]["token"].clone();
    assert!(token.is_string(), "the journal entry is kept");
    let (_, second) = launch(&h, &cookie, &ws, cwd);
    assert_eq!(second["run"]["status"], "failed", "{second}");
    assert_eq!(count(&log, "workspace create --cwd"), 1, "not retried");
    assert_eq!(
        state_json(dir.path())["herdr_workspace_intents"][0]["token"],
        token,
        "the token is never overwritten"
    );
    assert_eq!(count(&log, "tab create"), 0);
}

#[test]
fn a_journal_that_cannot_be_cleared_fails_the_launch_with_a_named_reason() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_WS_CREATE", "fail_blocksave"),
        ],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "failed", "{run}");
    let detail = run_detail(&h, &cookie, &run);
    assert!(
        detail.contains("could not record") && detail.contains("workspace"),
        "{detail}"
    );
    assert_eq!(count(&log, "tab create"), 0);
}

#[test]
fn names_starting_with_a_dash_cannot_break_the_workspace_label() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "-x", "-y");
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["run"]["status"], "running", "{run}");
    let label = fake_workspaces(dir.path())[0]["label"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(label.starts_with("-x / -y [drover:"), "{label}");
}

#[test]
fn a_snapshot_without_a_workspace_list_is_unreadable_and_creates_no_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("FAKE_HERDR_LOG", log.to_str().unwrap()),
            ("FAKE_HERDR_WORKSPACES", ""),
        ],
    );
    let cookie = login(&h);
    let ws = named_workstream(&h, &cookie, "Alpha", "Feature");
    let (_, run) = launch(&h, &cookie, &ws, dir.path().to_str().unwrap());
    // Herdr requires `workspaces` in a snapshot. Without it the session is not
    // readable, so the launch refuses like an unsupported Herdr: no workspace
    // is created and nothing falls back to another one.
    assert_eq!(run["run"]["status"], "failed", "{run}");
    let detail = run_detail(&h, &cookie, &run);
    assert!(
        detail.contains("Workspace grouping is unavailable")
            && detail.contains("does not list workspaces"),
        "{detail}"
    );
    assert_eq!(count(&log, "workspace create --cwd"), 0);
    assert_eq!(count(&log, "tab create"), 0);
    assert!(state_json(dir.path())
        .get("herdr_workspace_intents")
        .is_none());
}

// ---- Remote Markview sessions through a same-port forward (R07, ticket 24) ----
// SYNTHETIC: the "remote" spoke is a real `drover spoke` process on this machine reached
// through the fake ssh relay, with the stand-in `markview` above. Both "ends" share one
// loopback, so the forward is a stand-in too: a wrapper `ssh` that records every `-L`
// invocation and sleeps instead of tunnelling. No real ssh forward is ever started, and no
// real host is used. The real remote proof is owner-run; see docs/artifacts.md.
const FAKE_FORWARD_SSH: &str = r##"#!/usr/bin/env python3
import os, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[1:]
if '-L' in args:
    open(os.path.join(HERE, 'forward.log'), 'a').write(' '.join(args) + '\n')
    if os.path.exists(os.path.join(HERE, 'forward-fails')):
        sys.stderr.write('bind [127.0.0.1]: Address already in use\n')
        sys.exit(255)
    end = time.time() + 600
    while time.time() < end:
        time.sleep(0.2)
    sys.exit(0)
os.execv(sys.argv[0] + '.relay', [sys.argv[0] + '.relay'] + args)
"##;

struct MarkviewRemote {
    _tools: MarkviewFixture,
    wrapper: std::path::PathBuf,
    // Declared before the hub and spoke so any leftover Markview or forward is stopped first.
    _reaper: RemoteSessionReaper,
    hub: Hub,
    cookie: String,
    dir: tempfile::TempDir,
    hub_dir: std::path::PathBuf,
    hub_args: Vec<String>,
    spoke: Spoke,
}
impl MarkviewRemote {
    fn new(spoke_env: &[(&str, &str)], hub_env: &[(&str, &str)]) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let tools = MarkviewFixture::new();
        let dir = tempfile::tempdir().unwrap();
        let p = std::fs::canonicalize(dir.path()).unwrap();
        let bin = p.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let wrapper = bin.join("ssh");
        std::fs::write(&wrapper, FAKE_FORWARD_SSH).unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(FAKE_SSH, bin.join("ssh.relay")).unwrap();
        let tools_bin = tools.bin();
        let mut env = vec![("DROVER_MARKVIEW_BIN", tools_bin.as_str())];
        env.extend_from_slice(spoke_env);
        let spoke = start_spoke(&p.join("spoke"), &env);
        let (down, pids) = (p.join("ssh-down"), p.join("ssh-pids"));
        let mut hub_env = hub_env.to_vec();
        hub_env.push(("FAKE_HERDR_LOG", "/dev/null"));
        hub_env.push(("FAKE_SSH_DOWN", down.to_str().unwrap()));
        hub_env.push(("FAKE_SSH_PIDFILE", pids.to_str().unwrap()));
        let extra: Vec<String> = [
            "--host",
            "linux=fakehost",
            "--ssh-bin",
            wrapper.to_str().unwrap(),
            "--remote-drover",
            env!("CARGO_BIN_EXE_drover"),
            "--spoke-socket",
            spoke.socket.to_str().unwrap(),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        std::fs::create_dir_all(p.join("hub")).unwrap();
        let hub = start_args(&p.join("hub"), "demo", FAKE_HERDR, &hub_env, &extra);
        let hub_args = extra.clone();
        let cookie = login(&hub);
        wait_host(&hub, &cookie, "the host to connect", |h| {
            h["state"] == "connected" && h["spoke_id"].is_string()
        });
        Self {
            _reaper: RemoteSessionReaper(p.join("hub")),
            _tools: tools,
            wrapper,
            hub,
            cookie,
            hub_dir: p.join("hub"),
            hub_args,
            dir,
            spoke,
        }
    }
    /// Stop the hub and start another on the same state with different environment.
    fn restart_hub(&mut self, hub_env: &[(&str, &str)]) {
        self.hub.child.kill().ok();
        self.hub.child.wait().ok();
        let mut env = hub_env.to_vec();
        env.push(("FAKE_HERDR_LOG", "/dev/null"));
        self.hub = start_args(&self.hub_dir, "demo", FAKE_HERDR, &env, &self.hub_args);
        self.cookie = login(&self.hub);
        wait_host(&self.hub, &self.cookie, "the host to connect", |h| {
            h["state"] == "connected" && h["spoke_id"].is_string()
        });
    }
    fn docs(&self, name: &str) -> std::path::PathBuf {
        let docs = std::fs::canonicalize(self.dir.path())
            .unwrap()
            .join("remote-work")
            .join(name);
        std::fs::create_dir_all(&docs).unwrap();
        docs
    }
    fn forwards(&self) -> Vec<String> {
        std::fs::read_to_string(self.wrapper.with_file_name("forward.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
    /// Attach a file on the remote host `linux`; returns its artifact id.
    fn attach(&self, path: &std::path::Path) -> String {
        let (_, project) = post(
            &self.hub,
            &self.cookie,
            "/api/projects",
            r#"{"name":"Remote Markview"}"#,
        );
        let project_id = project["project"]["id"].as_str().unwrap().to_string();
        let body = serde_json::json!({"scope":{"kind":"project","id":project_id},"reference":{"kind":"file","host":"linux","path":path},"group":"doc"}).to_string();
        let (status, attached) = post(&self.hub, &self.cookie, "/api/artifacts/attach", &body);
        assert_eq!(status, 200, "{attached}");
        attached["artifact"]["id"].as_str().unwrap().to_string()
    }
    fn open(&self, artifact: &str, review: bool) -> (u16, serde_json::Value) {
        open_markview(&self.hub, &self.cookie, artifact, review)
    }
    fn sessions(&self) -> serde_json::Value {
        markview_data(&self.hub, &self.cookie)["sessions"].clone()
    }
}
/// Stops every remote Markview and forward a test started, verifying identity first. The
/// "remote" is this machine, so the recorded PID is checked as if local; the hub itself never does.
struct RemoteSessionReaper(std::path::PathBuf);
impl Drop for RemoteSessionReaper {
    fn drop(&mut self) {
        let Ok(text) = std::fs::read_to_string(state_file(&self.0)) else {
            return;
        };
        for session in json(&text)["artifact_data"]["markview"]["sessions"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Ok(mut session) =
                serde_json::from_value::<drover::artifacts::MarkviewSession>(session.clone())
            else {
                continue;
            };
            if let Some(forward) = &session.forward {
                let _ = drover::artifacts::stop_forward(forward);
            }
            if session.running() {
                session.host = "local".into();
                let _ = drover::artifacts::stop_markview_process(&session);
            }
        }
    }
}
fn process_listing(pid: u64) -> String {
    markview_args(pid)
}
fn recorded_session(hub_dir: &std::path::Path, id: &str) -> drover::artifacts::MarkviewSession {
    let state = json(&std::fs::read_to_string(state_file(hub_dir)).unwrap());
    let session = state["artifact_data"]["markview"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no recorded session {id}"))
        .clone();
    serde_json::from_value(session).unwrap()
}

#[test]
fn synthetic_remote_markview_without_a_declared_browser_shows_the_exact_ssh_command() {
    let r = MarkviewRemote::new(&[], &[]);
    let docs = r.docs("plain");
    std::fs::write(docs.join("design.md"), "# Design\n").unwrap();
    let artifact = r.attach(&docs.join("design.md"));
    let (status, opened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{opened}");
    let session = &opened["session"];
    let port = session["port"].as_u64().unwrap();
    assert_eq!(session["host"], "linux");
    assert_eq!(session["root"], docs.to_string_lossy().as_ref());
    assert_eq!(session["forward"]["state"], "command");
    assert_eq!(
        session["forward"]["command"],
        format!("ssh -N -L 127.0.0.1:{port}:127.0.0.1:{port} -- fakehost")
    );
    assert!(session["forward"]["detail"]
        .as_str()
        .unwrap()
        .contains("read-only page"));
    assert_eq!(opened["url"], format!("http://127.0.0.1:{port}/"));
    assert!(
        r.forwards().is_empty(),
        "the hub must not start a forward unless the owner declared the browser is on the hub: {:?}",
        r.forwards()
    );
    // The spoke, not the hub, owns the process: the owner view hides PIDs and ssh internals.
    assert_eq!(session["pid"], 0);
    assert!(session["forward"]["pid"] == 0 && session["forward"]["args"] == serde_json::json!([]));
    assert!(markview_port_open(port));
    assert!(docs.join(".markview").is_dir());
    let key = format!("linux:{}", docs.display());
    assert!(markview_data(&r.hub, &r.cookie)["created_dirs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d == key.as_str()));
    let id = session["id"].as_str().unwrap().to_string();
    let recorded = recorded_session(&r.hub_dir, &id);
    let args = process_listing(recorded.pid as u64);
    assert!(
        args.contains("--serve")
            && args.contains("--annotate")
            && args.contains(&format!("--port {port}")),
        "{args}"
    );
    // Reopening reuses the verified remote session.
    let (_, again) = r.open(&artifact, false);
    assert_eq!(again["reused"], true, "{again}");
    assert_eq!(again["session"]["id"], id.as_str());
    let (status, stopped) = stop_markview(&r.hub, &r.cookie, &id);
    assert_eq!(status, 200, "{stopped}");
    assert!(!markview_port_open(port));
    assert_eq!(process_listing(recorded.pid as u64), "");
    assert!(docs.join(".markview").is_dir(), "never deleted");
    assert!(r.sessions().as_array().unwrap().is_empty());
}

/// The remote-shares-loopback seam tells the stand-in remote Markview and the hub's forward
/// apart by listing listener PIDs, which needs `lsof`; tests that rely on it skip without it.
fn lsof_available() -> bool {
    Command::new("lsof").arg("-v").output().is_ok()
}

#[test]
fn synthetic_remote_markview_starts_a_hub_forward_only_when_the_browser_is_declared_on_the_hub() {
    if !lsof_available() {
        eprintln!("SKIPPED: lsof is not available");
        return;
    }
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    let docs = r.docs("hub");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (status, opened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{opened}");
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let port = opened["session"]["port"].as_u64().unwrap();
    assert_eq!(opened["session"]["forward"]["state"], "running");
    let forward = recorded_session(&r.hub_dir, &id).forward.unwrap();
    assert!(forward.pid > 0 && forward.process.is_some());
    let expected = format!("-L 127.0.0.1:{port}:127.0.0.1:{port} -- fakehost");
    let listing = process_listing(forward.pid as u64);
    assert!(
        listing.contains("-N")
            && listing.contains(&expected)
            && listing.contains("ExitOnForwardFailure=yes"),
        "{listing}"
    );
    assert_eq!(r.forwards().len(), 1, "{:?}", r.forwards());
    // Reuse keeps the same verified forward instead of starting another.
    let (_, again) = r.open(&artifact, false);
    assert_eq!(again["reused"], true);
    assert_eq!(r.forwards().len(), 1);
    assert_eq!(
        recorded_session(&r.hub_dir, &id).forward.unwrap().pid,
        forward.pid
    );
    // A stop ends the remote session and only Drover's own forward.
    let (status, stopped) = stop_markview(&r.hub, &r.cookie, &id);
    assert_eq!(status, 200, "{stopped}");
    wait_for_state("the forward to exit", Duration::from_secs(5), || {
        process_listing(forward.pid as u64).is_empty()
    });
    assert!(!markview_port_open(port));
}

#[test]
fn synthetic_remote_markview_forward_loss_is_rebuilt_and_a_foreign_process_is_never_signaled() {
    if !lsof_available() {
        eprintln!("SKIPPED: lsof is not available");
        return;
    }
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    let docs = r.docs("loss");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let first = recorded_session(&r.hub_dir, &id).forward.unwrap();
    // Kill the forward as a network drop would; the next open rebuilds it.
    stop_forward_for_test(&first);
    wait_for_state("the forward to exit", Duration::from_secs(5), || {
        process_listing(first.pid as u64).is_empty()
    });
    let (status, again) = r.open(&artifact, false);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["reused"], true);
    let second = recorded_session(&r.hub_dir, &id).forward.unwrap();
    assert_ne!(second.pid, first.pid);
    assert_eq!(r.forwards().len(), 2);
    // Corrupt the recorded identity so it names a process Drover did not start: a stop must
    // refuse to signal it and say so.
    let mut foreign = Command::new("sleep").arg("30").spawn().unwrap();
    let stopped_first = {
        let mut f = second.clone();
        f.pid = foreign.id();
        drover::artifacts::stop_forward(&f)
    };
    assert!(
        stopped_first.is_err(),
        "a process that is not the recorded forward must not be signaled"
    );
    assert!(
        foreign.try_wait().unwrap().is_none(),
        "foreign process was signaled"
    );
    let _ = foreign.kill();
    let _ = foreign.wait();
    stop_markview(&r.hub, &r.cookie, &id);
}
fn stop_forward_for_test(forward: &drover::artifacts::MarkviewForward) {
    drover::artifacts::stop_forward(forward).expect("stop the test's own forward");
}

#[test]
fn synthetic_remote_markview_port_mismatch_is_a_read_only_page_failure_state() {
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    std::fs::write(r.wrapper.with_file_name("forward-fails"), "").unwrap();
    let docs = r.docs("mismatch");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (status, opened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{opened}");
    let forward = &opened["session"]["forward"];
    assert_eq!(forward["state"], "port_mismatch", "{opened}");
    assert!(forward["detail"]
        .as_str()
        .unwrap()
        .starts_with("Read-only page"));
    let port = opened["session"]["port"].as_u64().unwrap();
    assert_eq!(
        forward["command"],
        format!("ssh -N -L 127.0.0.1:{port}:127.0.0.1:{port} -- fakehost")
    );
    assert_eq!(forward["pid"], 0);
    // The session stays recorded so the owner can stop it; no forward process is left.
    let id = opened["session"]["id"].as_str().unwrap();
    assert!(r
        .sessions()
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == id));
    assert_eq!(stop_markview(&r.hub, &r.cookie, id).0, 200);
}

#[test]
fn synthetic_remote_markview_idle_stop_ends_the_session_and_its_forward() {
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_MARKVIEW_IDLE_SECS", "1"),
        ],
    );
    let docs = r.docs("idle");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let port = opened["session"]["port"].as_u64().unwrap();
    let recorded = recorded_session(&r.hub_dir, &id);
    let (pid, forward_pid) = (recorded.pid as u64, recorded.forward.unwrap().pid as u64);
    wait_for_state("the idle sweep", Duration::from_secs(25), || {
        r.sessions().as_array().unwrap().is_empty()
    });
    assert!(!markview_port_open(port));
    assert_eq!(process_listing(pid), "");
    wait_for_state("the forward to exit", Duration::from_secs(5), || {
        process_listing(forward_pid).is_empty()
    });
    let (status, reopened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{reopened}");
    assert_eq!(reopened["reused"], false);
    stop_markview(
        &r.hub,
        &r.cookie,
        reopened["session"]["id"].as_str().unwrap(),
    );
}

#[test]
fn synthetic_remote_markview_review_verdict_comes_from_the_spoke() {
    let r = MarkviewRemote::new(&[], &[]);
    let docs = r.docs("review");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    r._tools.set("verdict", "");
    let (status, opened) = r.open(&artifact, true);
    assert_eq!(status, 200, "{opened}");
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    assert_eq!(opened["session"]["kind"], "review");
    let args = process_listing(recorded_session(&r.hub_dir, &id).pid as u64);
    assert!(
        args.contains("--review") && args.contains("--gate"),
        "{args}"
    );
    r._tools.set("verdict", "changes");
    wait_for_state("the review verdict", Duration::from_secs(20), || {
        r.sessions()
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id.as_str() && s["verdict"].is_object())
    });
    let finished = r
        .sessions()
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(finished["verdict"]["outcome"], "changes_requested");
    assert_eq!(finished["verdict"]["source"], "review_stdout");
    assert!(finished["ended_ms"].is_u64());
}

#[test]
fn synthetic_remote_markview_refuses_roots_by_the_remote_hosts_own_home() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    std::fs::create_dir_all(home_path.join(".ssh")).unwrap();
    std::fs::create_dir_all(home_path.join("project")).unwrap();
    std::fs::write(home_path.join("loose.md"), "# loose\n").unwrap();
    std::fs::write(home_path.join(".ssh/notes.md"), "# keys\n").unwrap();
    std::fs::write(home_path.join("project/ok.md"), "# ok\n").unwrap();
    let r = MarkviewRemote::new(&[("HOME", home_path.to_str().unwrap())], &[]);
    for (path, why) in [
        (home_path.join("loose.md"), "home directory"),
        (home_path.join(".ssh/notes.md"), "credentials"),
    ] {
        let artifact = r.attach(&path);
        let (status, refused) = r.open(&artifact, false);
        assert_eq!(status, 400, "{path:?}: {refused}");
        let error = refused["error"].as_str().unwrap();
        assert!(
            error.contains("Choose a narrower folder") && error.contains(why),
            "{path:?}: {error}"
        );
    }
    assert!(!home_path.join(".markview").exists());
    // The hub's HOME is irrelevant: a root fine by the remote's own HOME opens.
    let artifact = r.attach(&home_path.join("project/ok.md"));
    let (status, opened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{opened}");
    stop_markview(&r.hub, &r.cookie, opened["session"]["id"].as_str().unwrap());
    assert!(r.sessions().as_array().unwrap().is_empty());
}

#[test]
fn synthetic_remote_markview_reports_actionable_failures() {
    let r = MarkviewRemote::new(&[], &[]);
    let docs = r.docs("fail");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    // Missing source on the remote host.
    let gone = r.attach(&docs.join("nope.md"));
    let (status, missing) = r.open(&gone, false);
    assert_eq!(status, 400, "{missing}");
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("Source missing"),
        "{missing}"
    );
    // Markview too old on the remote host.
    r._tools.set("mode", "old");
    let (status, old) = r.open(&artifact, false);
    assert_eq!(status, 400, "{old}");
    assert!(
        old["error"]
            .as_str()
            .unwrap()
            .contains("missing or too old"),
        "{old}"
    );
    r._tools.set("mode", "");
    // A port already used on the source host is refused by the spoke with its own kind.
    let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    let reply = spoke_rpc(
        &r.spoke,
        serde_json::json!({"op":"markview_open","path":docs.join("a.md"),"review":false,"port":port,"session_id":"mv_abc123"}),
    );
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["error"]["kind"], "port_in_use", "{reply}");
    drop(taken);
    // An unknown or forged session is never checked or signaled by the spoke.
    let reply = spoke_rpc(
        &r.spoke,
        serde_json::json!({"op":"markview_stop","session":{"id":"nope","artifact_id":"","kind":"serve","root":"/","target":"/","collection":false,"annotate":true,"read_only":false,"port":1,"pid":1,"started_ms":0,"last_used_ms":0}}),
    );
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["error"]["kind"], "bad_request", "{reply}");
}

#[test]
fn synthetic_remote_markview_reopen_without_the_declaration_stops_the_old_forward_it_owns() {
    if !lsof_available() {
        eprintln!("SKIPPED: lsof is not available");
        return;
    }
    let mut r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    let docs = r.docs("orphan");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let first = recorded_session(&r.hub_dir, &id).forward.unwrap();
    assert!(first.pid > 0);
    // The owner drops the declaration and restarts the hub; the session is reused.
    r.restart_hub(&[]);
    let (status, again) = r.open(&artifact, false);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["reused"], true);
    // The running ssh -L must not be orphaned: it is stopped through its recorded
    // identity before the record is replaced by the command note.
    wait_for_state("the old forward to exit", Duration::from_secs(5), || {
        process_listing(first.pid as u64).is_empty()
    });
    assert_eq!(again["session"]["forward"]["state"], "command");
    assert_eq!(recorded_session(&r.hub_dir, &id).forward.unwrap().pid, 0);
    stop_markview(&r.hub, &r.cookie, &id);
}

#[test]
fn synthetic_remote_markview_a_forward_lost_after_open_is_shown_without_a_reopen() {
    if !lsof_available() {
        eprintln!("SKIPPED: lsof is not available");
        return;
    }
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    let docs = r.docs("lost");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let forward = recorded_session(&r.hub_dir, &id).forward.unwrap();
    stop_forward_for_test(&forward);
    wait_for_state("the forward to exit", Duration::from_secs(5), || {
        process_listing(forward.pid as u64).is_empty()
    });
    wait_for_state("the loss to be shown", Duration::from_secs(20), || {
        r.sessions()
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id.as_str() && s["forward"]["state"] == "failed")
    });
    let shown = r
        .sessions()
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap()
        .clone();
    assert!(shown["forward"]["detail"]
        .as_str()
        .unwrap()
        .contains("Forward lost"));
    assert!(shown["forward"]["command"]
        .as_str()
        .unwrap()
        .starts_with("ssh -N -L"));
    // The session stays recorded and is not restarted silently.
    assert!(shown["ended_ms"].is_null());
    assert_eq!(r.forwards().len(), 1);
    stop_markview(&r.hub, &r.cookie, &id);
}

#[test]
fn synthetic_remote_markview_stop_with_the_spoke_offline_keeps_the_record_and_retries() {
    let r = MarkviewRemote::new(&[], &[]);
    let docs = r.docs("offline");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let port = opened["session"]["port"].as_u64().unwrap();
    let (down, pids) = (r.dir.path().join("ssh-down"), r.dir.path().join("ssh-pids"));
    std::fs::write(&down, "").unwrap();
    cut_relays(&pids);
    let (status, refused) = stop_markview(&r.hub, &r.cookie, &id);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("not reachable"),
        "{refused}"
    );
    // Nothing was signaled or forgotten: the record and the process remain.
    assert!(r
        .sessions()
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == id.as_str() && s["ended_ms"].is_null()));
    assert!(markview_port_open(port));
    std::fs::remove_file(&down).unwrap();
    wait_host(&r.hub, &r.cookie, "the host to reconnect", |h| {
        h["state"] == "connected"
    });
    let (status, stopped) = stop_markview(&r.hub, &r.cookie, &id);
    assert_eq!(status, 200, "{stopped}");
    assert!(!markview_port_open(port));
}

// ---- Remote Herdr workspaces through the spoke (ticket 22; SYNTHETIC: fake ssh and fake Herdr) ----

fn remote_workspaces_path(r: &Remote) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{}.workspaces.json", r.panes.display()))
}

fn remote_workspaces(r: &Remote) -> Vec<serde_json::Value> {
    std::fs::read_to_string(remote_workspaces_path(r))
        .map(|text| serde_json::from_str(&text).unwrap())
        .unwrap_or_default()
}

fn set_remote_workspaces(r: &Remote, workspaces: &[serde_json::Value]) {
    std::fs::write(
        remote_workspaces_path(r),
        serde_json::to_vec(workspaces).unwrap(),
    )
    .unwrap();
}

/// Launch on host `linux` and wait until the run leaves `launching`.
fn remote_launch_settled(h: &Hub, cookie: &str, ws: &str, cwd: &str) -> serde_json::Value {
    let (st, v) = remote_launch(h, cookie, ws, cwd);
    assert_eq!(st, 200, "{v}");
    let id = v["run"]["id"].as_str().unwrap().to_string();
    wait_until("the remote run to leave launching", || {
        run_view(h, cookie, &id)["status"] != "launching"
    });
    run_view(h, cookie, &id)
}

fn connected_remote(spoke_env: &[(&str, &str)]) -> (Remote, String) {
    let r = remote(spoke_env);
    wait_host(&r.hub, &r.cookie, "the host to connect", |h| {
        h["state"] == "connected" && h["spoke_id"].is_string()
    });
    let ws = named_workstream(&r.hub, &r.cookie, "Alpha", "Feature");
    (r, ws)
}

#[test]
fn remote_runs_share_one_owned_workspace_created_by_the_spoke() {
    let (r, ws) = connected_remote(&[]);
    let cwd = r._dir.path().to_str().unwrap();
    let first = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    assert_eq!(first["status"], "running", "{first}");
    let second = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    assert_eq!(second["status"], "running", "{second}");
    // The spoke's Herdr created the workspace once; the hub's own Herdr saw nothing.
    assert_eq!(count(&r.spoke_log, "workspace create --cwd"), 1);
    assert_eq!(count(&r.spoke_log, "tab create --workspace w2 "), 2);
    assert_eq!(count(&r.spoke_log, "tab create --workspace w1 "), 0);
    let hub_log = r._dir.path().join("hub-herdr.log");
    assert_eq!(count(&hub_log, "workspace create"), 0);
    assert_eq!(count(&hub_log, "tab create"), 0);
    let workspaces = remote_workspaces(&r);
    assert_eq!(workspaces.len(), 1, "{workspaces:?}");
    let binding = state_json(r._dir.path().join("hub").as_path())["herdr_workspaces"][0].clone();
    assert_eq!(binding["host"], "linux", "{binding}");
    assert_eq!(binding["workspace_id"], workspaces[0]["workspace_id"]);
    let label = workspaces[0]["label"].as_str().unwrap();
    assert!(label.starts_with("Alpha / Feature "), "{label}");
    assert!(label.ends_with(&format!("[drover:{}]", binding["token"].as_str().unwrap())));
    assert!(
        !first["detail"]
            .as_str()
            .unwrap()
            .contains("grouping skipped"),
        "{first}"
    );
}

#[test]
fn a_remote_workspace_with_a_different_marker_is_refused_and_never_adopted() {
    let (r, ws) = connected_remote(&[]);
    let cwd = r._dir.path().to_str().unwrap();
    let first = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    assert_eq!(first["status"], "running", "{first}");
    let mut workspaces = remote_workspaces(&r);
    workspaces[0]["label"] = "Somebody else's workspace".into();
    set_remote_workspaces(&r, &workspaces);
    let refused = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    assert_eq!(refused["status"], "failed", "{refused}");
    let detail = refused["detail"].as_str().unwrap();
    assert!(
        detail.contains("no longer carries Drover's marker"),
        "{detail}"
    );
    assert!(detail.contains("will not adopt"), "{detail}");
    assert_eq!(count(&r.spoke_log, "workspace create --cwd"), 1);
    assert_eq!(count(&r.spoke_log, "tab create"), 1, "no tab anywhere");
    assert_eq!(remote_workspaces(&r).len(), 1);
    let pinned = run_view(&r.hub, &r.cookie, first["id"].as_str().unwrap());
    assert_eq!(pinned["pane_id"], first["pane_id"]);
}

#[test]
fn a_deleted_remote_workspace_is_recreated_rebound_and_recorded() {
    let (r, ws) = connected_remote(&[]);
    let cwd = r._dir.path().to_str().unwrap();
    let first = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    assert_eq!(first["status"], "running", "{first}");
    let hub_state = r._dir.path().join("hub");
    let before = state_json(&hub_state)["herdr_workspaces"][0].clone();
    set_remote_workspaces(&r, &[]);
    let second = remote_launch_settled(&r.hub, &r.cookie, &ws, cwd);
    assert_eq!(second["status"], "running", "{second}");
    assert_eq!(count(&r.spoke_log, "workspace create --cwd"), 2);
    let after = state_json(&hub_state)["herdr_workspaces"][0].clone();
    assert_ne!(after["token"], before["token"]);
    assert_eq!(
        after["workspace_id"],
        remote_workspaces(&r)[0]["workspace_id"]
    );
    wait_until("workspace_recreated ledger entry", || {
        std::fs::read_to_string(ledger_file(&hub_state))
            .unwrap_or_default()
            .contains("workspace_recreated")
    });
    assert_eq!(count(&r.spoke_log, "tab close"), 0);
}

#[test]
fn a_lost_remote_create_reply_is_matched_by_marker_and_never_retried() {
    for mode in ["lost", "signal"] {
        let (r, ws) = connected_remote(&[("FAKE_HERDR_WS_CREATE", mode)]);
        let run = remote_launch_settled(&r.hub, &r.cookie, &ws, r._dir.path().to_str().unwrap());
        assert_eq!(run["status"], "running", "{mode}: {run}");
        assert_eq!(count(&r.spoke_log, "workspace create --cwd"), 1, "{mode}");
        assert_eq!(remote_workspaces(&r).len(), 1, "{mode}");
        let state = state_json(&r._dir.path().join("hub"));
        assert_eq!(
            state["herdr_workspaces"][0]["workspace_id"],
            remote_workspaces(&r)[0]["workspace_id"],
            "{mode}"
        );
        assert!(state.get("herdr_workspace_intents").is_none(), "{mode}");
    }
}

#[test]
fn a_spoke_whose_herdr_lacks_workspace_create_is_a_named_refusal_without_fallback() {
    let (r, ws) = connected_remote(&[("FAKE_HERDR_NO_WORKSPACE_API", "1")]);
    let run = remote_launch_settled(&r.hub, &r.cookie, &ws, r._dir.path().to_str().unwrap());
    assert_eq!(run["status"], "failed", "{run}");
    let detail = run["detail"].as_str().unwrap();
    assert!(detail.contains("0.9.5 or newer is required"), "{detail}");
    assert_eq!(count(&r.spoke_log, "tab create"), 0, "no fallback tab");
}

/// A stand-in for `drover` on a host that still runs PROTOCOL 5: it relays
/// to the real relay but reports protocol 5 and answers a workspace operation
/// the way an older spoke does, with `bad_request` and an unknown variant.
fn write_old_spoke_shim(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("old-drover.py");
    std::fs::write(
        &path,
        format!(
            r#"#!/usr/bin/env python3
import json, subprocess, sys
child = subprocess.Popen([{real:?}] + sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
for line in sys.stdin:
    op = json.loads(line).get("op", "")
    if op in ("workspace_probe", "workspaces", "create_workspace"):
        out = {{"ok": False, "error": {{"kind": "bad_request", "message": "bad request: unknown variant `" + op + "`, expected one of `hello`"}}}}
        print(json.dumps(out), flush=True)
        continue
    child.stdin.write(line); child.stdin.flush()
    reply = child.stdout.readline()
    if op == "hello":
        out = json.loads(reply)
        out["data"]["protocol"] = 5
        out["data"]["capabilities"] = ["hello-build"]
        reply = json.dumps(out) + "\n"
    sys.stdout.write(reply); sys.stdout.flush()
"#,
            real = env!("CARGO_BIN_EXE_drover")
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn an_older_spoke_gets_a_named_disabled_reason_and_the_run_still_launches() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let spoke_log = p.join("spoke-herdr.log");
    let panes = p.join("panes.json");
    write_pane_snapshot(&panes, launched_snapshot()).unwrap();
    let spoke = start_spoke(
        &p.join("spoke"),
        &[
            ("FAKE_HERDR_LOG", spoke_log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let shim = write_old_spoke_shim(p);
    let hub = start_args(
        &p.join("hub"),
        "demo",
        FAKE_HERDR,
        &[("FAKE_HERDR_LOG", p.join("hub-herdr.log").to_str().unwrap())],
        &[
            "--host".into(),
            "linux=fakehost".into(),
            "--ssh-bin".into(),
            FAKE_SSH.into(),
            "--remote-drover".into(),
            shim.to_str().unwrap().into(),
            "--spoke-socket".into(),
            spoke.socket.to_str().unwrap().into(),
        ],
    );
    let cookie = login(&hub);
    wait_host(&hub, &cookie, "the older spoke to connect", |h| {
        h["state"] == "connected"
    });
    let ws = named_workstream(&hub, &cookie, "Alpha", "Feature");
    let run = remote_launch_settled(&hub, &cookie, &ws, p.to_str().unwrap());
    assert_eq!(run["status"], "running", "{run}");
    let detail = run["detail"].as_str().unwrap();
    assert!(detail.contains("workspace grouping skipped"), "{detail}");
    assert!(detail.contains("PROTOCOL 6"), "{detail}");
    // Today's placement: the session's first workspace; nothing reached its Herdr.
    assert_eq!(count(&spoke_log, "workspace create"), 0);
    assert_eq!(count(&spoke_log, "tab create --workspace w1 "), 1);
    assert!(state_json(&p.join("hub")).get("herdr_workspaces").is_none());
}

/// What the shim spoke does with `create_workspace`.
#[derive(Clone, Copy)]
enum ShimCreate {
    /// Relay it to the real spoke.
    Relay,
    /// Answer `bad_request` the way the real spoke answers a label or
    /// directory it will not pass to Herdr: before Herdr, nothing created.
    BadRequest,
    /// Answer another error kind, which says nothing about whether it ran.
    OtherError,
    /// Exit without a reply: the link drops and the outcome is unknown.
    DropReply,
}

/// A stand-in for `drover` on the execution host, relaying to the real relay.
/// `protocol` is what its Hello reports. `inline_guidance` makes its
/// `prepare_run` reply carry the 1.3 KB agent guidance inline, as a protocol 5
/// spoke does. `create` decides what it does with `create_workspace`.
/// A `protocol` of 0 leaves the field out of Hello.
fn write_shim_spoke(
    dir: &std::path::Path,
    protocol: u32,
    inline_guidance: bool,
    create: ShimCreate,
) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("shim-drover.py");
    std::fs::write(
        &path,
        format!(
            r#"#!/usr/bin/env python3
import json, subprocess, sys
child = subprocess.Popen([{real:?}] + sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
for line in sys.stdin:
    op = json.loads(line).get("op", "")
    if op == "create_workspace" and {create_mode} == "bad_request":
        out = {{"ok": False, "error": {{"kind": "bad_request", "message": "workspace create needs an absolute directory and a label of at most 512 bytes; nothing was sent to Herdr"}}}}
        print(json.dumps(out), flush=True)
        continue
    if op == "create_workspace" and {create_mode} == "other_error":
        out = {{"ok": False, "error": {{"kind": "unavailable", "message": "the spoke could not reach Herdr"}}}}
        print(json.dumps(out), flush=True)
        continue
    if op == "create_workspace" and {create_mode} == "drop":
        sys.exit(1)
    child.stdin.write(line); child.stdin.flush()
    reply = child.stdout.readline()
    out = json.loads(reply)
    if op == "hello":
        if {protocol} == 0:
            out["data"].pop("protocol", None)
        else:
            out["data"]["protocol"] = {protocol}
    if op == "prepare_run" and {inline_guidance}:
        out["data"] += ["--append-system-prompt", "G" * 1300]
    sys.stdout.write(json.dumps(out) + "\n"); sys.stdout.flush()
"#,
            real = env!("CARGO_BIN_EXE_drover"),
            create_mode = match create {
                ShimCreate::Relay => "\"relay\"",
                ShimCreate::BadRequest => "\"bad_request\"",
                ShimCreate::OtherError => "\"other_error\"",
                ShimCreate::DropReply => "\"drop\"",
            },
            inline_guidance = if inline_guidance { "True" } else { "False" },
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A hub whose host `linux` is reached through `write_shim_spoke`, not yet
/// waited on.
fn shimmed_hub(
    protocol: u32,
    inline_guidance: bool,
    create: ShimCreate,
) -> (tempfile::TempDir, std::path::PathBuf, Hub, String, Spoke) {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let spoke_log = p.join("spoke-herdr.log");
    let panes = p.join("panes.json");
    write_pane_snapshot(&panes, launched_snapshot()).unwrap();
    let spoke = start_spoke(
        &p.join("spoke"),
        &[
            ("FAKE_HERDR_LOG", spoke_log.to_str().unwrap()),
            ("FAKE_HERDR_PANES", panes.to_str().unwrap()),
        ],
    );
    let shim = write_shim_spoke(p, protocol, inline_guidance, create);
    let hub = start_args(
        &p.join("hub"),
        "demo",
        FAKE_HERDR,
        &[("FAKE_HERDR_LOG", p.join("hub-herdr.log").to_str().unwrap())],
        &[
            "--host".into(),
            "linux=fakehost".into(),
            "--ssh-bin".into(),
            FAKE_SSH.into(),
            "--remote-drover".into(),
            shim.to_str().unwrap().into(),
            "--spoke-socket".into(),
            spoke.socket.to_str().unwrap().into(),
        ],
    );
    let cookie = login(&hub);
    (dir, spoke_log, hub, cookie, spoke)
}

/// A hub whose host `linux` is reached through `write_shim_spoke`.
fn shimmed_remote(
    protocol: u32,
    inline_guidance: bool,
    create: ShimCreate,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    Hub,
    String,
    String,
    Spoke,
) {
    let (dir, spoke_log, hub, cookie, spoke) = shimmed_hub(protocol, inline_guidance, create);
    wait_host(&hub, &cookie, "the shimmed spoke to connect", |h| {
        h["state"] == "connected"
    });
    let ws = named_workstream(&hub, &cookie, "Alpha", "Feature");
    (dir, spoke_log, hub, cookie, ws, spoke)
}

#[test]
fn a_protocol_5_spokes_inline_guidance_launch_says_the_spoke_must_be_upgraded() {
    let (dir, spoke_log, hub, cookie, ws, _spoke) = shimmed_remote(5, true, ShimCreate::Relay);
    let run = remote_launch_settled(&hub, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["status"], "failed", "{run}");
    let detail = run["detail"].as_str().unwrap();
    assert!(detail.contains("speaks protocol 5"), "{detail}");
    assert!(detail.contains("Upgrade Drover on that host"), "{detail}");
    assert!(detail.contains("tools/upgrade-spoke.py"), "{detail}");
    // It names what the hub saw (the older protocol) and hedges the cause.
    assert!(detail.contains("most likely explains it"), "{detail}");
    assert!(
        detail.contains(
            "shorten the Drover state directory path or the model name if that does not help"
        ),
        "{detail}"
    );
    assert!(!detail.contains("and returns the"), "{detail}");
    assert!(
        !detail.contains("Shorten the Drover state directory"),
        "{detail}"
    );
    assert_eq!(count(&spoke_log, "tab create"), 0, "nothing reached Herdr");
}

#[test]
fn a_current_spokes_overlong_launch_keeps_the_shorten_the_path_message() {
    let (dir, spoke_log, hub, cookie, ws, _spoke) = shimmed_remote(6, true, ShimCreate::Relay);
    let run = remote_launch_settled(&hub, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["status"], "failed", "{run}");
    let detail = run["detail"].as_str().unwrap();
    assert!(
        detail.contains("Shorten the Drover state directory path or the model name"),
        "{detail}"
    );
    assert!(!detail.contains("Upgrade Drover"), "{detail}");
    assert_eq!(count(&spoke_log, "tab create"), 0, "nothing reached Herdr");
}

#[test]
fn a_spoke_bad_request_to_create_workspace_is_a_definite_refusal_with_its_message() {
    let (dir, spoke_log, hub, cookie, ws, _spoke) =
        shimmed_remote(6, false, ShimCreate::BadRequest);
    let run = remote_launch_settled(&hub, &cookie, &ws, dir.path().to_str().unwrap());
    assert_eq!(run["status"], "failed", "{run}");
    let detail = run["detail"].as_str().unwrap();
    assert!(detail.contains("label of at most 512 bytes"), "{detail}");
    assert!(!detail.contains("unknown outcome"), "{detail}");
    assert_eq!(count(&spoke_log, "tab create"), 0);
    // Nothing was created, so no journal entry holds the next create back.
    assert!(state_json(&dir.path().join("hub"))
        .get("herdr_workspace_intents")
        .is_none());
    let again = remote_launch_settled(&hub, &cookie, &ws, dir.path().to_str().unwrap());
    let detail = again["detail"].as_str().unwrap();
    assert!(!detail.contains("unknown outcome"), "{detail}");
}

/// Any create refusal except the spoke's own pre-Herdr `bad_request` leaves the
/// outcome unknown: the journal entry stays and holds the next create back.
fn assert_create_outcome_is_unknown_and_held(create: ShimCreate) {
    let (dir, spoke_log, hub, cookie, ws, _spoke) = shimmed_remote(6, false, create);
    let cwd = dir.path().to_str().unwrap();
    let run = remote_launch_settled(&hub, &cookie, &ws, cwd);
    assert_eq!(run["status"], "failed", "{run}");
    let detail = run["detail"].as_str().unwrap();
    assert!(detail.contains("unknown outcome"), "{detail}");
    assert_eq!(count(&spoke_log, "tab create"), 0);
    let intents = &state_json(&dir.path().join("hub"))["herdr_workspace_intents"];
    assert_eq!(intents.as_array().map(Vec::len), Some(1), "{intents}");
    let again = remote_launch_settled(&hub, &cookie, &ws, cwd);
    let detail = again["detail"].as_str().unwrap();
    assert!(
        detail.contains("unknown outcome and is not retried"),
        "{detail}"
    );
    assert_eq!(count(&spoke_log, "workspace create --cwd"), 0);
}

#[test]
fn a_spoke_error_other_than_bad_request_to_create_workspace_is_an_unknown_outcome_with_the_hold() {
    assert_create_outcome_is_unknown_and_held(ShimCreate::OtherError);
}

#[test]
fn a_dropped_reply_to_create_workspace_is_an_unknown_outcome_with_the_hold() {
    assert_create_outcome_is_unknown_and_held(ShimCreate::DropReply);
}

#[test]
fn a_hello_without_a_protocol_is_refused_at_the_handshake_and_no_launch_is_attempted() {
    // The handshake gate refuses it, so the launch-line fallback never sees an
    // unknown protocol on a connected host: the host stays unreachable.
    let (dir, spoke_log, hub, cookie, _spoke) = shimmed_hub(0, true, ShimCreate::Relay);
    wait_host(
        &hub,
        &cookie,
        "the protocol-less spoke to be refused",
        |h| h["state"] == "unreachable",
    );
    let detail = host_view(&hub, &cookie, "linux")["detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(detail.contains("speaks protocol unknown"), "{detail}");
    assert_eq!(
        count(&spoke_log, "tab create"),
        0,
        "{}",
        dir.path().display()
    );
}

#[test]
fn the_spoke_offers_workspace_operations_under_protocol_6_and_a_capability() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let spoke = start_spoke(
        &dir.path().join("spoke"),
        &[("FAKE_HERDR_LOG", log.to_str().unwrap())],
    );
    let hello = spoke_rpc(&spoke, serde_json::json!({"op":"hello"}));
    assert_eq!(hello["data"]["protocol"], 6, "{hello}");
    assert!(hello["data"]["capabilities"]
        .as_array()
        .unwrap()
        .contains(&"herdr-workspaces".into()));
    let probe = spoke_rpc(&spoke, serde_json::json!({"op":"workspace_probe"}));
    assert_eq!(probe["ok"], true, "{probe}");
    let create = serde_json::json!({"op":"create_workspace","request_id":"w-1","cwd":"/tmp","label":"A / B [drover:t]"});
    let created = spoke_rpc(&spoke, create.clone());
    assert_eq!(created["ok"], true, "{created}");
    // A repeated request ID returns the journalled reply and creates nothing.
    assert_eq!(spoke_rpc(&spoke, create)["data"], created["data"]);
    assert_eq!(count(&log, "workspace create --cwd"), 1);
    let listed = spoke_rpc(&spoke, serde_json::json!({"op":"workspaces"}));
    assert_eq!(listed["data"][0]["label"], "A / B [drover:t]", "{listed}");
    // Bounds: an over-long label is refused before Herdr is called.
    let long = spoke_rpc(
        &spoke,
        serde_json::json!({"op":"create_workspace","request_id":"w-2","cwd":"/tmp","label":"x".repeat(4096)}),
    );
    assert_eq!(long["ok"], false, "{long}");
    assert_eq!(count(&log, "workspace create --cwd"), 1);
}
