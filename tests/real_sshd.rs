//! Live proof: the hub's SSH relay against a real `sshd` on loopback.
//!
//! Everything is generated into a temporary directory: host keys, a client
//! key, `sshd_config`, `known_hosts` and the client config. Nothing reads the
//! caller's `~/.ssh`, `SSH_AUTH_SOCK` or any existing Drover state. The spoke
//! behind the relay uses the synthetic Herdr fixture, so only the SSH
//! transport and the handshake are real.
//!
//! Remaining limit: sshd runs the remote `drover relay` through the current
//! user's login shell with the passwd HOME, so that user's shell startup files
//! can run. `HOME`, `XDG_*` and `SSH_AUTH_SOCK` are overridden or removed for
//! the sshd and doctor processes, but sshd resets HOME for its sessions.
//!
//! Without `sshd` the tests skip, unless `DROVER_REQUIRE_REAL_SSHD=1` (set in
//! CI), where a missing `sshd` is a failure.
//!
//! sshd runs the remote command through the current user's login shell, so a
//! user whose shell is `nologin` or `false` (such as `nobody`) cannot be
//! logged in as. The tests skip with a printed message for that user, unless
//! `DROVER_REQUIRE_REAL_SSHD=1`, where they run and fail as before.

use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

fn find_sshd() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend(["/usr/sbin", "/usr/local/sbin", "/opt/homebrew/sbin"].map(PathBuf::from));
    dirs.into_iter()
        .map(|d| d.join("sshd"))
        .find(|p| p.is_file())
}

fn keygen(path: &Path) {
    let out = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "drover-test", "-f"])
        .arg(path)
        .output()
        .expect("ssh-keygen");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// Fields drop in declaration order: kill sshd and the spoke before the temp
// directory they use is removed.
struct Env {
    _sshd: Guard,
    _spoke: Guard,
    _dir: tempfile::TempDir,
    dir: PathBuf,
    user: String,
    socket: PathBuf,
    port: u16,
}

/// USER, then LOGNAME, then `id -un`; fails with a clear message, not a bare unwrap.
fn current_user() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .ok()
        .filter(|u| !u.is_empty())
        .or_else(|| {
            let out = Command::new("id").arg("-un").output().ok()?;
            let name = String::from_utf8(out.stdout).ok()?.trim().to_string();
            (!name.is_empty()).then_some(name)
        })
        .expect("cannot determine the current user: USER and LOGNAME are unset and `id -un` failed")
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Whether a passwd login shell is one that refuses every login.
fn shell_refuses_login(shell: &str) -> bool {
    matches!(
        Path::new(shell).file_name().and_then(|n| n.to_str()),
        Some("nologin" | "false")
    )
}

/// The current user's login shell from the passwd database, if it has one.
/// A failed lookup is `None`, which callers read as "do not skip".
/// `getpwuid_r` writes into a local buffer, so parallel tests cannot clobber
/// each other the way the shared record of `getpwuid` can.
fn login_shell() -> Option<String> {
    login_shell_with_buffer(1024)
}

fn login_shell_with_buffer(mut size: usize) -> Option<String> {
    use std::ffi::CStr;
    loop {
        let mut buf = vec![0 as libc::c_char; size];
        // SAFETY: an all-zero passwd is a valid out-parameter for getpwuid_r.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: entry, buf and found are live locals; buf's length is passed.
        let status = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut entry,
                buf.as_mut_ptr(),
                buf.len(),
                &mut found,
            )
        };
        if status == libc::ERANGE && size < 1 << 20 {
            size *= 4;
            continue;
        }
        if status != 0 || found.is_null() || entry.pw_shell.is_null() {
            return None;
        }
        // SAFETY: pw_shell points into buf, which is alive and NUL terminated.
        return Some(
            unsafe { CStr::from_ptr(entry.pw_shell) }
                .to_string_lossy()
                .into_owned(),
        );
    }
}

#[test]
fn login_shell_is_the_same_from_parallel_threads_and_grows_a_small_buffer() {
    let expected = login_shell();
    let threads: Vec<_> = (0..8)
        .map(|_| std::thread::spawn(|| (0..200).map(|_| login_shell()).collect::<Vec<_>>()))
        .collect();
    for thread in threads {
        for seen in thread.join().unwrap() {
            assert_eq!(seen, expected);
        }
    }
    // A buffer too small for the record is retried, not read as "no shell".
    assert_eq!(login_shell_with_buffer(1), expected);
}

/// Returns None when sshd is absent, or the user cannot log in, and neither is required.
fn start() -> Option<Env> {
    let Some(sshd) = find_sshd() else {
        assert!(
            std::env::var("DROVER_REQUIRE_REAL_SSHD").as_deref() != Ok("1"),
            "DROVER_REQUIRE_REAL_SSHD=1 but no sshd was found"
        );
        eprintln!("skipping: no sshd on this machine");
        return None;
    };
    if let Some(shell) = login_shell().filter(|s| shell_refuses_login(s)) {
        if std::env::var("DROVER_REQUIRE_REAL_SSHD").as_deref() != Ok("1") {
            eprintln!(
                "skipping: this user's login shell is {shell}, so sshd cannot log in as it; \
                 run as a user with a login shell, or set DROVER_REQUIRE_REAL_SSHD=1 to fail instead"
            );
            return None;
        }
    }
    // A short path keeps the Unix socket under the platform's length limit.
    let tmp = tempfile::Builder::new()
        .prefix("dsd")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    keygen(&dir.join("host_key"));
    keygen(&dir.join("client_key"));
    let user = current_user();
    std::fs::copy(dir.join("client_key.pub"), dir.join("authorized_keys")).unwrap();
    let host_pub = std::fs::read_to_string(dir.join("host_key.pub")).unwrap();
    let mut parts = host_pub.split_whitespace();
    let known = format!(
        "sshd-test {} {}\n",
        parts.next().unwrap(),
        parts.next().unwrap()
    );
    std::fs::write(dir.join("known_hosts"), known).unwrap();

    let mut sshd_child = None;
    let mut port = 0;
    for _ in 0..5 {
        port = free_port();
        std::fs::write(
            dir.join("sshd_config"),
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {d}/host_key\nPidFile {d}/sshd.pid\n\
                 AuthorizedKeysFile {d}/authorized_keys\nPasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\nPubkeyAuthentication yes\nUsePAM no\n\
                 StrictModes no\nAllowUsers {user}\nLogLevel ERROR\n",
                d = dir.display()
            ),
        )
        .unwrap();
        let mut child = Command::new(&sshd)
            .args(["-D", "-e", "-f"])
            .arg(dir.join("sshd_config"))
            .env_remove("SSH_AUTH_SOCK")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_CACHE_HOME")
            .env_remove("XDG_RUNTIME_DIR")
            .env("HOME", &dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start sshd");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut up = false;
        while Instant::now() < deadline {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                up = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if up {
            sshd_child = Some(Guard(child));
            break;
        }
        child.kill().ok();
        child.wait().ok();
    }
    let sshd_guard = sshd_child.expect("sshd did not start");
    write_client_config(&dir, &user, port, "known_hosts");

    let state = dir.join("spoke");
    let socket = dir.join("spoke.sock");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let spoke = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["spoke", "--state-dir"])
        .arg(&state)
        .arg("--socket")
        .arg(&socket)
        .arg("--herdr-bin")
        .arg(fixtures.join("fake-herdr.sh"))
        .args(["--herdr-session", "demo"])
        .env("HOME", &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start spoke");
    let spoke_guard = Guard(spoke);
    let deadline = Instant::now() + Duration::from_secs(15);
    while !socket.exists() {
        assert!(Instant::now() < deadline, "spoke socket never appeared");
        std::thread::sleep(Duration::from_millis(50));
    }
    Some(Env {
        _sshd: sshd_guard,
        _spoke: spoke_guard,
        _dir: tmp,
        dir,
        user,
        socket,
        port,
    })
}

fn write_client_config(dir: &Path, user: &str, port: u16, known_hosts: &str) {
    std::fs::write(
        dir.join("ssh_config"),
        format!(
            "Host sshd-test\n  HostName 127.0.0.1\n  Port {port}\n  User {user}\n  \
             IdentityFile {d}/client_key\n  IdentitiesOnly yes\n  IdentityAgent none\n  \
             UserKnownHostsFile {d}/{known_hosts}\n  GlobalKnownHostsFile /dev/null\n  \
             HostKeyAlias sshd-test\n  HashKnownHosts no\n",
            d = dir.display()
        ),
    )
    .unwrap();
}

/// Run `drover doctor --host sshd-test` and return its "SSH spoke connection" check.
fn doctor(env: &Env) -> serde_json::Value {
    let wrapper = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sshd/ssh-wrapper.sh");
    let out = Command::new(env!("CARGO_BIN_EXE_drover"))
        .args([
            "doctor",
            "--cli",
            "claude",
            "--host",
            "sshd-test",
            "--ssh-bin",
        ])
        .arg(&wrapper)
        .arg("--remote-drover")
        .arg(env!("CARGO_BIN_EXE_drover"))
        .arg("--spoke-socket")
        .arg(&env.socket)
        .env("DROVER_REAL_SSHD_CONFIG", env.dir.join("ssh_config"))
        .env("HOME", &env.dir)
        .env_remove("SSH_AUTH_SOCK")
        .output()
        .expect("run doctor");
    let checks: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("doctor JSON: {e}\n{}", String::from_utf8_lossy(&out.stderr)));
    checks
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "SSH spoke connection")
        .unwrap_or_else(|| panic!("no SSH spoke connection check in {checks}"))
        .clone()
}

#[test]
fn real_sshd_connects_and_hello_carries_the_build_label() {
    let Some(env) = start() else { return };
    let check = doctor(&env);
    let detail = check["detail"].as_str().unwrap();
    assert_eq!(check["outcome"], "pass", "{detail}");
    // Hub and spoke are the same binary, so the Hello build equals the hub's.
    let label = Command::new(env!("CARGO_BIN_EXE_drover"))
        .arg("--version")
        .output()
        .unwrap();
    let label = String::from_utf8(label.stdout).unwrap();
    let label = label.trim().trim_start_matches("drover ").to_string();
    assert!(
        detail.contains(&format!("Spoke build: {label};")),
        "spoke build label {label:?} not in: {detail}"
    );
}

#[test]
fn real_sshd_refuses_a_changed_host_key() {
    let Some(env) = start() else { return };
    // Positive control: the same setup connects with the right key.
    assert_eq!(doctor(&env)["outcome"], "pass");
    let other = env.dir.join("other_key");
    keygen(&other);
    let public = std::fs::read_to_string(env.dir.join("other_key.pub")).unwrap();
    let mut parts = public.split_whitespace();
    std::fs::write(
        env.dir.join("wrong_hosts"),
        format!(
            "sshd-test {} {}\n",
            parts.next().unwrap(),
            parts.next().unwrap()
        ),
    )
    .unwrap();
    write_client_config(&env.dir, &env.user, env.port, "wrong_hosts");
    let check = doctor(&env);
    let detail = check["detail"].as_str().unwrap();
    assert_ne!(check["outcome"], "pass", "{detail}");
    assert_eq!(check["ok"], false);
    assert!(
        detail.contains("Host key verification failed")
            || detail.contains("REMOTE HOST IDENTIFICATION HAS CHANGED"),
        "expected a host-key failure, got: {detail}"
    );
}

#[test]
fn real_sshd_refuses_an_unknown_host_key() {
    let Some(env) = start() else { return };
    std::fs::write(env.dir.join("empty_hosts"), "").unwrap();
    write_client_config(&env.dir, &env.user, env.port, "empty_hosts");
    let check = doctor(&env);
    let detail = check["detail"].as_str().unwrap();
    assert_ne!(check["outcome"], "pass", "{detail}");
    assert_eq!(check["ok"], false);
    assert!(
        detail.contains("Host key verification failed"),
        "expected a host-key failure, got: {detail}"
    );
}

#[test]
fn a_nologin_or_false_shell_is_not_a_login_user() {
    for shell in [
        "/usr/sbin/nologin",
        "/sbin/nologin",
        "/bin/false",
        "/usr/bin/false",
    ] {
        assert!(shell_refuses_login(shell), "{shell}");
    }
    for shell in ["/bin/sh", "/bin/bash", "/bin/zsh", "", "/usr/bin/falsey"] {
        assert!(!shell_refuses_login(shell), "{shell}");
    }
}
