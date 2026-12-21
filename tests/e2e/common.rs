use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) struct Hub {
    pub(crate) child: ChildGuard,
    pub(crate) port: u16,
    pub(crate) token: String,
    // Fields drop in declaration order: reap the child before removing its tools.
    pub(crate) _authentication: tempfile::TempDir,
}

/// Own the process from the instant spawn succeeds, including readiness failures.
pub(crate) struct ChildGuard(pub(crate) Child);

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

pub(crate) fn read_line_with_timeout<R: Read + std::os::fd::AsRawFd>(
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

pub(crate) fn configure_test_child(command: &mut Command, env: &[(&str, &str)]) {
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

/// Each helper returns a path in the hub's tier layout under `root`, creating
/// the tier directory so tests can write there directly.
pub(crate) fn tier_file(root: &std::path::Path, tier: &str, name: &str) -> std::path::PathBuf {
    let dir = root.join(tier);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

pub(crate) fn state_file(root: &std::path::Path) -> std::path::PathBuf {
    tier_file(root, "state", "state.json")
}

pub(crate) fn hub_socket(root: &std::path::Path) -> std::path::PathBuf {
    tier_file(root, "state", "hub.sock")
}

pub(crate) fn ledger_file(root: &std::path::Path) -> std::path::PathBuf {
    tier_file(root, "share", "ledger.jsonl")
}

pub(crate) fn registry_file(root: &std::path::Path) -> std::path::PathBuf {
    tier_file(root, "config", "registry.toml")
}

/// A store on the tier layout, as the hub opens it.
pub(crate) fn open_store(root: &std::path::Path) -> drover::state::Store {
    let registry = drover::registry::RegistryHandle::open(&registry_file(root)).unwrap();
    drover::state::Store::open_full(state_file(root), registry, Some(ledger_file(root))).unwrap()
}

/// The id of the first project in the hub's registry.
pub(crate) fn first_project_id(root: &std::path::Path) -> serde_json::Value {
    let (registry, _) = drover::registry::load(&registry_file(root))
        .unwrap()
        .unwrap();
    serde_json::json!(registry.projects[0].id)
}

pub(crate) fn start(dir: &std::path::Path, session: &str) -> Hub {
    start_with(dir, session, &[])
}

pub(crate) const FAKE_HERDR: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-herdr.sh");

pub(crate) fn start_with(dir: &std::path::Path, session: &str, env: &[(&str, &str)]) -> Hub {
    start_bin(dir, session, FAKE_HERDR, env)
}

pub(crate) fn start_bin(
    dir: &std::path::Path,
    session: &str,
    bin: &str,
    env: &[(&str, &str)],
) -> Hub {
    start_args(dir, session, bin, env, &[])
}

pub(crate) fn start_args(
    dir: &std::path::Path,
    session: &str,
    bin: &str,
    env: &[(&str, &str)],
    extra: &[String],
) -> Hub {
    start_selection(dir, Some(session), bin, env, extra)
}

pub(crate) fn start_selection(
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
pub(crate) fn synthetic_authentication() -> tempfile::TempDir {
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

pub(crate) fn synthetic_authentication_path(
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
pub(crate) fn req(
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

pub(crate) fn req_raw(
    port: u16,
    method: &str,
    path: &str,
    host: &str,
    cookie: Option<&str>,
    body: Option<&str>,
) -> (u16, String, String) {
    req_with(port, method, path, host, cookie, body, &[])
}

pub(crate) fn req_with(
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

pub(crate) fn login(h: &Hub) -> String {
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

pub(crate) fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).unwrap()
}

pub(crate) fn wait_until(what: &str, f: impl FnMut() -> bool) {
    wait_for_state(what, Duration::from_secs(20), f);
}

pub(crate) fn wait_for_state(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    poll_until_every(what, limit, Duration::from_millis(100), || {
        if done() {
            Ok(())
        } else {
            Err("condition not yet true")
        }
    });
}

/// Poll `probe` until it returns `Ok`, then return that value. While it returns
/// `Err(observed)` the loop sleeps `poll` and tries again; after `budget` it
/// panics with `label` and the last observed value, so a timeout says what the
/// test was waiting for and what it saw last.
///
/// Replaces the hand-written `deadline` + `sleep(50 ms)` loops. Waits that prove
/// something does NOT happen (`assert_call_counts_stay`, the fixed observation
/// windows in `launch.rs` and `maps.rs`) are deliberately left as they are: a
/// wait for absence has no state to poll for, only a window to watch.
pub(crate) fn poll_until_every<T, O: std::fmt::Debug>(
    label: &str,
    budget: Duration,
    poll: Duration,
    mut probe: impl FnMut() -> Result<T, O>,
) -> T {
    let deadline = Instant::now() + budget;
    loop {
        let observed = match probe() {
            Ok(done) => return done,
            Err(observed) => observed,
        };
        assert!(
            Instant::now() < deadline,
            "timed out after {budget:?} waiting for {label}; last observed: {observed:?}"
        );
        std::thread::sleep(poll);
    }
}

/// Wait until `observe` returns the string `expected`; a timeout names `label`
/// and the last value seen. For the common "this field becomes that value" wait.
pub(crate) fn poll_until_eq(
    label: &str,
    mut observe: impl FnMut() -> serde_json::Value,
    expected: &str,
) {
    poll_until(label, || {
        let seen = observe();
        if seen == expected {
            Ok(())
        } else {
            Err(seen)
        }
    });
}

/// `poll_until_every` with the usual 10 s budget and 50 ms poll.
pub(crate) fn poll_until<T, O: std::fmt::Debug>(
    label: &str,
    probe: impl FnMut() -> Result<T, O>,
) -> T {
    poll_until_every(
        label,
        Duration::from_secs(10),
        Duration::from_millis(50),
        probe,
    )
}

pub(crate) fn failed_start_stderr(command: &mut Command, description: &str) -> String {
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

pub(crate) struct ReadOnlyDirectory {
    path: std::path::PathBuf,
    permissions: std::fs::Permissions,
}
impl ReadOnlyDirectory {
    pub(crate) fn new(path: &std::path::Path) -> Self {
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

/// Create a project and workstream; return the workstream ID.
pub(crate) fn workstream(h: &Hub, cookie: &str) -> String {
    named_workstream(h, cookie, "P", "W")
}

pub(crate) fn post(h: &Hub, cookie: &str, path: &str, body: &str) -> (u16, serde_json::Value) {
    let host = format!("127.0.0.1:{}", h.port);
    let (st, _, b) = req(h.port, "POST", path, &host, Some(cookie), Some(body));
    (st, json(&b))
}

pub(crate) struct Spoke {
    pub(crate) child: ChildGuard,
    pub(crate) socket: std::path::PathBuf,
    pub(crate) _authentication: Option<tempfile::TempDir>,
}

pub(crate) fn start_spoke(dir: &std::path::Path, env: &[(&str, &str)]) -> Spoke {
    start_spoke_session(dir, env, "demo")
}

pub(crate) fn start_spoke_session(
    dir: &std::path::Path,
    env: &[(&str, &str)],
    session: &str,
) -> Spoke {
    start_spoke_selection(dir, env, Some(session))
}

pub(crate) fn start_spoke_selection(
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

pub(crate) fn get(h: &Hub, cookie: &str, path: &str) -> serde_json::Value {
    let host = format!("127.0.0.1:{}", h.port);
    let (_, _, b) = req(h.port, "GET", path, &host, Some(cookie), None);
    json(&b)
}

pub(crate) fn count(log: &std::path::Path, needle: &str) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains(needle))
        .count()
}

pub(crate) fn doctor_output(args: &[&str]) -> serde_json::Value {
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

pub(crate) fn diagnostic<'a>(checks: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    checks
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == name)
        .unwrap()
}

pub(crate) fn filesystem_fault_shim(dir: &std::path::Path) -> std::path::PathBuf {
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

/// The synthetic `claude` script with an unreadable auth status: its
/// authentication is Unable to determine, so a launch waits for Launch anyway.
pub(crate) fn inconclusive_claude_status(script: &str) -> String {
    let inconclusive = script.replace(
        r#"claude:auth:status:2) printf '%s\n' '{"loggedIn":true,"authMethod":"claude.ai"}'; exit 0;;"#,
        r#"claude:auth:status:2) printf '%s\n' 'status unavailable'; exit 0;;"#,
    );
    assert_ne!(inconclusive, script);
    inconclusive
}

/// Make the hub's synthetic `claude` report an unreadable auth status.
pub(crate) fn make_claude_status_inconclusive(h: &Hub) {
    let executable = h._authentication.path().join("claude");
    let script = std::fs::read_to_string(&executable).unwrap();
    std::fs::write(&executable, inconclusive_claude_status(&script)).unwrap();
}

pub(crate) fn named_workstream(h: &Hub, cookie: &str, project: &str, workstream: &str) -> String {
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

/// Launch and poll until the run leaves `launching`.
pub(crate) fn launch(h: &Hub, cookie: &str, ws: &str, cwd: &str) -> (u16, serde_json::Value) {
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
    v["run"] = poll_until("the launch to finish", || {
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
            Ok(run)
        } else {
            Err(run)
        }
    });
    (st, v)
}

pub(crate) fn run_view(h: &Hub, cookie: &str, id: &str) -> serde_json::Value {
    get(h, cookie, &format!("/api/runs/{id}/detail/v1"))["run"].clone()
}

/// Snapshot with one Claude pane whose terminal and session are chosen by the caller.
pub(crate) fn snapshot(terminal: &str, session: &str, agent: &str) -> String {
    format!(
        r#"{{"result":{{"panes":[{{"pane_id":"w1:p1","terminal_id":"{terminal}","workspace_id":"w1","tab_id":"w1:t1","agent_status":"idle","agent":"{agent}","agent_session":{{"value":"{session}"}},"cwd":"/work"}},{{"pane_id":"w1:p2","terminal_id":"term_b","workspace_id":"w1","tab_id":"w1:t1"}}]}}}}"#
    )
}

/// A generated MCP config is created and then written, so it can exist while
/// still empty or partial. Ready means the whole JSON document is readable.
pub(crate) fn mcp_config_ready(path: &std::path::Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .is_some()
}

/// A stdio MCP client speaking to `drover mcp` as the config's command line.
pub(crate) struct McpClient {
    pub(crate) child: Child,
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
    pub(crate) fn from_config(path: &str) -> Self {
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
    pub(crate) fn from_command(command: &str, args: &[String]) -> Self {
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

    pub(crate) fn send(&mut self, method: &str, params: serde_json::Value) -> u64 {
        let id = self.next;
        self.next += 1;
        let msg = serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let w = self.child.stdin.as_mut().unwrap();
        writeln!(w, "{msg}").unwrap();
        id
    }

    pub(crate) fn recv(&mut self) -> serde_json::Value {
        let line = read_line_with_timeout(&mut self.out, Duration::from_secs(30)).unwrap();
        json(&line)
    }

    pub(crate) fn worker_context(&mut self) -> serde_json::Value {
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

    pub(crate) fn tool_send(&mut self, name: &str, args: serde_json::Value) -> u64 {
        self.send(
            "tools/call",
            serde_json::json!({"name": name, "arguments": args}),
        )
    }

    pub(crate) fn tool(&mut self, name: &str, args: serde_json::Value) -> (bool, String) {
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

pub(crate) fn questions(h: &Hub, cookie: &str) -> serde_json::Value {
    let host = format!("127.0.0.1:{}", h.port);
    json(&req(h.port, "GET", "/api/questions", &host, Some(cookie), None).2)["questions"].clone()
}

pub(crate) fn wait_for_question(h: &Hub, cookie: &str) -> serde_json::Value {
    poll_until("a question to arrive", || {
        let all = questions(h, cookie);
        match all.as_array().unwrap().first() {
            Some(q) => Ok(q.clone()),
            None => Err(all),
        }
    })
}

/// Observe for more than two 2-second monitor/wake cycles. A one-shot read
/// immediately after a reply cannot exclude work queued by that reply.
pub(crate) fn assert_call_counts_stay(log: &std::path::Path, expected: &[(&str, usize)]) {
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

pub(crate) fn write_pane_snapshot(
    path: &std::path::Path,
    bytes: impl AsRef<[u8]>,
) -> std::io::Result<()> {
    let mut staged = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    staged.write_all(bytes.as_ref())?;
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod poll_until_tests {
    use super::*;

    #[test]
    fn returns_the_value_once_the_probe_succeeds() {
        let mut calls = 0;
        let got = poll_until_every(
            "third call",
            Duration::from_secs(5),
            Duration::from_millis(1),
            || {
                calls += 1;
                if calls == 3 {
                    Ok(calls)
                } else {
                    Err(calls)
                }
            },
        );
        assert_eq!(got, 3);
    }

    #[test]
    fn a_timeout_names_the_label_and_the_last_observed_value() {
        // The probe counts its own calls, so the check does not depend on how
        // many fit in the budget: the message must carry the call count of the
        // last probe, whatever the machine load.
        let calls = std::cell::Cell::new(0);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            poll_until_every::<(), _>(
                "the widget to settle",
                Duration::from_millis(30),
                Duration::from_millis(1),
                || {
                    calls.set(calls.get() + 1);
                    Err(format!("state-{}", calls.get()))
                },
            )
        }))
        .unwrap_err();
        let message = caught
            .downcast_ref::<String>()
            .cloned()
            .expect("panic carries a formatted message");
        assert!(
            message.contains("waiting for the widget to settle"),
            "{message}"
        );
        assert!(
            message.ends_with(&format!("last observed: \"state-{}\"", calls.get())),
            "{message}"
        );
    }
}
