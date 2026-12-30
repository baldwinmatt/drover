//! Synthetic loopback fixtures exercise the production authority and routes.
use drover::browser_login::Tickets;
use std::sync::Arc;

#[tokio::test]
async fn ticket_exchange_uses_existing_session_and_removes_url_credentials() {
    let tickets = Arc::new(Tickets::default());
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", tcp.local_addr().unwrap());
    let router = drover::http::router_with_tickets(
        "/unused".into(),
        "manual-token".into(),
        19792,
        tickets.clone(),
    );
    let server = tokio::spawn(async move {
        axum::serve(tcp, router).await.unwrap();
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    // The TCP fixture stays on 127.0.0.1: alternate 127/8 addresses need not be
    // configured on this host to verify the production Host guard and exchange.
    for host in [
        "127.0.0.2:7878",
        "127.99.12.34",
        "[0:0:0:0:0:0:0:1]:80",
        "localhost:7878",
    ] {
        let alternate = tickets.mint();
        let response = client
            .get(format!("{base}/login?ticket={alternate}"))
            .header("host", host)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 303, "supported loopback Host {host}");
        assert!(response.headers().contains_key("set-cookie"));
    }
    for host in [
        "192.0.2.1:7878",
        "example.test",
        "127.0.0.1.evil.test",
        "[::1].evil.test",
        "evil@127.0.0.1",
    ] {
        assert_eq!(
            client
                .get(format!("{base}/api/session"))
                .header("host", host)
                .send()
                .await
                .unwrap()
                .status(),
            403,
            "refused non-loopback Host {host}"
        );
    }
    let ticket = tickets.mint();
    let url = format!("{base}/login?ticket={ticket}");
    let (a, b) = tokio::join!(client.get(&url).send(), client.get(&url).send());
    let replies = [a.unwrap(), b.unwrap()];
    assert!(replies
        .iter()
        .all(|r| r.status() == 303 && r.headers()["location"] == "/"));
    assert_eq!(
        replies
            .iter()
            .filter(|r| r.headers().contains_key("set-cookie"))
            .count(),
        1
    );
    let cookie = replies
        .iter()
        .find_map(|r| r.headers().get("set-cookie"))
        .unwrap()
        .to_str()
        .unwrap();
    assert!(cookie.contains("HttpOnly; SameSite=Strict; Path=/"));
    let session: serde_json::Value = client
        .get(format!("{base}/api/session"))
        .header("cookie", cookie.split(';').next().unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["authenticated"], true);
    let replay = client.get(&url).send().await.unwrap();
    assert!(!replay.headers().contains_key("set-cookie"));
    assert_eq!(replay.headers()["cache-control"], "no-store");
    assert_eq!(replay.headers()["referrer-policy"], "no-referrer");
    assert_eq!(
        client
            .get(&url)
            .header("host", "foreign.example")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .post(format!("{base}/api/login"))
            .json(&serde_json::json!({"token":"manual-token"}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .post(format!("{base}/api/login-ticket"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    server.abort();
}

#[tokio::test]
async fn mint_authenticates_selected_state_and_rejects_wrong_token() {
    use std::os::unix::fs::PermissionsExt;
    // Short path: Unix socket names are limited to approximately 100 bytes.
    let fixture = tempfile::Builder::new()
        .prefix("dv23-")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = std::fs::canonicalize(fixture.path()).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(dir.join("auth-token"), "owner-secret").unwrap();
    let listener = drover::daemon::bind(&dir.join("login.sock")).unwrap();
    drover::browser_login::publish_locator(&dir, &dir.join("login.sock")).unwrap();
    let tickets = Arc::new(Tickets::default());
    let server = tokio::spawn(drover::browser_login::serve(
        listener,
        "owner-secret".into(),
        dir.to_str().unwrap().into(),
        "[::1]:7878".parse().unwrap(),
        tickets.clone(),
    ));
    let url = drover::browser_login::mint(&dir).await.unwrap();
    assert!(url.starts_with("http://[::1]:7878/login?ticket="));
    assert!(tickets.redeem(url.split("ticket=").nth(1).unwrap()));
    let other = tempfile::Builder::new()
        .prefix("dv23-other-")
        .tempdir_in("/tmp")
        .unwrap();
    let other_dir = std::fs::canonicalize(other.path()).unwrap();
    std::fs::write(other_dir.join("auth-token"), "owner-secret").unwrap();
    drover::browser_login::publish_locator(&other_dir, &dir.join("login.sock")).unwrap();
    assert!(
        drover::browser_login::mint(&other_dir).await.is_err(),
        "even a shared token must not redirect the selected state identity"
    );
    std::fs::write(dir.join("auth-token"), "wrong-secret").unwrap();
    assert!(drover::browser_login::mint(&dir).await.is_err());
    server.abort();
}

struct HubProcess(i32);
impl Drop for HubProcess {
    fn drop(&mut self) {
        // SAFETY: this PID came from the selected fixture's private Unix peer,
        // which remains alive while its socket is used by the test.
        unsafe {
            libc::kill(self.0, libc::SIGTERM);
        }
    }
}
fn fixture(port: u16) -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix("dv23-")
        .tempdir_in("/tmp")
        .unwrap();
    let mut document = drover::settings::Document::default();
    document.config.restart.listen = format!("127.0.0.1:{port}").parse().unwrap();
    document.config.restart.herdr_bin = "/usr/bin/false".into();
    // A pending directory is guidance, never a redirection on startup.
    document.config.restart.state_dir = Some(dir.path().join("pending-migration"));
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config").join("config.json"),
        serde_json::to_vec(&document).unwrap(),
    )
    .unwrap();
    dir
}
async fn open(dir: &std::path::Path) -> std::process::Output {
    tokio::process::Command::new(env!("CARGO_BIN_EXE_drover"))
        .arg("open")
        .arg("--state-dir")
        .arg(dir)
        .arg("--no-browser")
        .output()
        .await
        .unwrap()
}
fn login_url(output: &std::process::Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find(|l| l.starts_with("http://"))
        .unwrap()
        .into()
}

#[tokio::test]
async fn concurrent_open_starts_once_reuses_effective_config_and_restart_invalidates() {
    use std::os::unix::fs::PermissionsExt;
    let dir = fixture(0);
    let (a, b, c) = tokio::join!(open(dir.path()), open(dir.path()), open(dir.path()));
    let peer = tokio::net::UnixStream::connect(
        drover::browser_login::control_socket(&dir.path().join("state")).unwrap(),
    )
    .await
    .unwrap();
    let guard = HubProcess(peer.peer_cred().unwrap().pid().unwrap());
    let urls = [login_url(&a), login_url(&b), login_url(&c)];
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let mut addresses = std::collections::HashSet::new();
    for url in &urls {
        let parsed = url::Url::parse(url).unwrap();
        addresses.insert(parsed.port().unwrap());
        let reply = client.get(url).send().await.unwrap();
        assert!(reply.headers().contains_key("set-cookie"));
    }
    assert_eq!(addresses.len(), 1);
    assert!(!dir.path().join("pending-migration").exists());
    assert_eq!(
        std::fs::metadata(dir.path().join("state").join("auth-token"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(
            drover::browser_login::control_socket(&dir.path().join("state")).unwrap()
        )
        .unwrap()
        .permissions()
        .mode()
            & 0o777,
        0o600
    );
    let unused = login_url(&open(dir.path()).await);
    let base = unused.split("/login?").next().unwrap();
    let manual = client.post(format!("{base}/api/login")).json(&serde_json::json!({"token": std::fs::read_to_string(dir.path().join("state").join("auth-token")).unwrap().trim()})).send().await.unwrap();
    let cookie = manual.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let settings: serde_json::Value = client
        .get(format!("{base}/api/settings"))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        settings["settings"]["effective"]["restart"]["herdr_bin"],
        "/usr/bin/false"
    );
    // Kill/reap by the native peer identity, then start a new selected hub.
    drop(peer);
    drop(guard);
    for _ in 0..100 {
        if tokio::net::UnixStream::connect(
            drover::browser_login::control_socket(&dir.path().join("state")).unwrap(),
        )
        .await
        .is_err()
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let next = login_url(&open(dir.path()).await);
    let peer = tokio::net::UnixStream::connect(
        drover::browser_login::control_socket(&dir.path().join("state")).unwrap(),
    )
    .await
    .unwrap();
    let _guard = HubProcess(peer.peer_cred().unwrap().pid().unwrap());
    let old_ticket = unused.split("ticket=").nth(1).unwrap();
    let new_base = next.split("/login?").next().unwrap();
    let rejected = client
        .get(format!("{new_base}/login?ticket={old_ticket}"))
        .send()
        .await
        .unwrap();
    assert!(!rejected.headers().contains_key("set-cookie"));
    assert!(String::from_utf8_lossy(&a.stdout).contains("ssh -N -L"));
    assert!(
        !std::fs::read_to_string(dir.path().join("state").join("hub-startup.log"))
            .unwrap()
            .contains("ticket=")
    );
}

#[tokio::test]
async fn occupied_port_is_an_error_and_foreign_hub_is_not_selected() {
    let dir = fixture(0);
    let first = login_url(&open(dir.path()).await);
    let peer = tokio::net::UnixStream::connect(
        drover::browser_login::control_socket(&dir.path().join("state")).unwrap(),
    )
    .await
    .unwrap();
    let _guard = HubProcess(peer.peer_cred().unwrap().pid().unwrap());
    let port = url::Url::parse(&first).unwrap().port().unwrap();
    let other = fixture(port);
    let output = open(other.path()).await;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("occupied listen port"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("ticket="));
    assert!(drover::browser_login::mint(other.path()).await.is_err());
}

#[tokio::test]
async fn ssh_does_not_launch_a_browser_and_launcher_failure_prints_url() {
    use std::os::unix::fs::PermissionsExt;
    let dir = fixture(0);
    let first = login_url(&open(dir.path()).await);
    let peer = tokio::net::UnixStream::connect(
        drover::browser_login::control_socket(&dir.path().join("state")).unwrap(),
    )
    .await
    .unwrap();
    let _guard = HubProcess(peer.peer_cred().unwrap().pid().unwrap());
    let executables = dir.path().join("bin");
    std::fs::create_dir(&executables).unwrap();
    let marker = dir.path().join("browser-called");
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let launcher = executables.join(program);
    std::fs::write(
        &launcher,
        format!("#!/bin/sh\n/usr/bin/touch '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700)).unwrap();
    let remote = tokio::process::Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["open", "--state-dir"])
        .arg(dir.path())
        .env("SSH_CONNECTION", "synthetic ssh session")
        .env("PATH", &executables)
        .output()
        .await
        .unwrap();
    let remote_url = login_url(&remote);
    assert!(!marker.exists());
    assert!(String::from_utf8_lossy(&remote.stdout).contains("ssh -N -L"));
    let fallback = tokio::process::Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["open", "--state-dir"])
        .arg(dir.path())
        .env_remove("SSH_CONNECTION")
        .env_remove("SSH_CLIENT")
        .env_remove("SSH_TTY")
        .env("DISPLAY", "synthetic:0")
        .env("PATH", &executables)
        .output()
        .await
        .unwrap();
    let fallback_url = login_url(&fallback);
    assert!(marker.exists());
    assert!(String::from_utf8_lossy(&fallback.stdout).contains("Could not open the browser"));
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    for url in [first, remote_url, fallback_url] {
        assert!(client
            .get(url)
            .send()
            .await
            .unwrap()
            .headers()
            .contains_key("set-cookie"));
    }
}

#[tokio::test]
async fn explicit_near_limit_socket_supports_long_state_directory_and_other_cwd() {
    let fixture = fixture(0);
    let dir = fixture.path().join("selected-state-directory-".repeat(5));
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(dir.join("config")).unwrap();
    std::fs::copy(
        fixture.path().join("config").join("config.json"),
        dir.join("config").join("config.json"),
    )
    .unwrap();
    let canonical = std::fs::canonicalize(fixture.path()).unwrap();
    let filename = "s".repeat(99 - canonical.as_os_str().len() - 1);
    let socket = canonical.join(filename);
    let control = drover::browser_login::adjacent_socket(&socket).unwrap();
    assert_eq!(control.as_os_str().len(), socket.as_os_str().len());
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_drover"));
    let mut hub = command
        .arg("hub")
        .arg("--state-dir")
        .arg(&dir)
        .arg("--socket")
        .arg(&socket)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let selected = std::fs::canonicalize(&dir).unwrap();
    let state_tier = selected.join("state");
    // Process startup has no useful bound on a loaded machine; this only stops a hang.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while let Err(error) = drover::browser_login::mint(&state_tier).await {
        assert!(
            hub.try_wait().unwrap().is_none(),
            "explicit hub startup failed"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "explicit hub never served logins: {error:#}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_drover"))
        .args(["open", "--state-dir"])
        .arg(&selected)
        .arg("--no-browser")
        .current_dir("/")
        .output()
        .await
        .unwrap();
    assert!(login_url(&output).contains("/login?ticket="));
    assert_eq!(
        drover::browser_login::control_socket(&state_tier).unwrap(),
        control
    );
    hub.kill().await.unwrap();
    hub.wait().await.unwrap();
}

#[tokio::test]
async fn selected_live_older_hub_without_login_control_is_not_replaced() {
    let fixture = fixture(0);
    let root = drover::startup::directory(fixture.path()).unwrap();
    let dir = drover::startup::directory(&root.join("state")).unwrap();
    let _older_hub_lock = drover::startup::lock_hub(&dir).unwrap();
    let _older_daemon = drover::daemon::bind(&dir.join("hub.sock")).unwrap();
    let output = open(&root).await;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("predates drover open"));
    assert!(
        !dir.join("hub-startup.log").exists(),
        "open spawned a competing writer"
    );
    assert!(!dir.join("auth-token").exists());
}

#[test]
fn control_bind_refuses_unrelated_stale_sockets_and_files() {
    use std::os::unix::{fs::MetadataExt, net::UnixListener};
    let fixture = tempfile::Builder::new()
        .prefix("dv23-")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = std::fs::canonicalize(fixture.path()).unwrap();
    let foreign = dir.join("foreign.sock");
    drop(UnixListener::bind(&foreign).unwrap());
    let inode = std::fs::symlink_metadata(&foreign).unwrap().ino();
    assert!(drover::browser_login::bind_control(&dir, &foreign).is_err());
    assert_eq!(std::fs::symlink_metadata(&foreign).unwrap().ino(), inode);
    let occupied = dir.join("owner-file");
    std::fs::write(&occupied, "unrelated file").unwrap();
    assert!(drover::browser_login::bind_control(&dir, &occupied).is_err());
    assert_eq!(
        std::fs::read_to_string(&occupied).unwrap(),
        "unrelated file"
    );
}

/// `bind_control` after the previous listener was dropped. Another test's child
/// can sit between fork and exec holding a copy of the dropped listener's fd
/// (every fd we open is CLOEXEC, so this ends at exec), which makes a stale
/// socket look live. Retry only that transient refusal, bounded.
fn bind_control_settled(
    dir: &std::path::Path,
    socket: &std::path::Path,
) -> anyhow::Result<drover::daemon::BoundSocket> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match drover::browser_login::bind_control(dir, socket) {
            Err(error)
                if error.to_string().contains("already listening")
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            result => return result,
        }
    }
}

#[tokio::test]
async fn owned_stale_control_can_restart_but_replaced_or_live_socket_is_refused() {
    use std::os::unix::net::UnixListener;
    let fixture = tempfile::Builder::new()
        .prefix("dv23-")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = std::fs::canonicalize(fixture.path()).unwrap();
    let socket = dir.join("owner.sock");
    let first = drover::browser_login::bind_control(&dir, &socket).unwrap();
    drover::browser_login::publish_locator(&dir, &socket).unwrap();
    assert!(drover::browser_login::bind_control(&dir, &socket).is_err());
    drop(first);
    let second = bind_control_settled(&dir, &socket).unwrap();
    drover::browser_login::publish_locator(&dir, &socket).unwrap();
    drop(second);
    // Keep the old inode alive under a different name to prevent inode reuse.
    std::fs::rename(&socket, dir.join("previous-owned.sock")).unwrap();
    drop(UnixListener::bind(&socket).unwrap());
    assert!(drover::browser_login::bind_control(&dir, &socket).is_err());
    assert!(socket.exists());
}

#[tokio::test]
async fn a_renumbered_device_does_not_strand_our_own_stale_control_socket() {
    let fixture = tempfile::Builder::new()
        .prefix("dv23-")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = std::fs::canonicalize(fixture.path()).unwrap();
    let socket = dir.join("owner.sock");
    drop(drover::browser_login::bind_control(&dir, &socket).unwrap());
    drover::browser_login::publish_locator(&dir, &socket).unwrap();
    // A locator written by an earlier build recorded a device that a reboot
    // has since renumbered.
    let path = drover::state::login_control_path(&dir);
    let mut locator: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    locator["device"] = serde_json::json!(1);
    std::fs::write(&path, serde_json::to_vec(&locator).unwrap()).unwrap();
    bind_control_settled(&dir, &socket).unwrap();
}

#[tokio::test]
async fn sign_out_ends_one_session_and_sign_out_everywhere_ends_all() {
    let tickets = Arc::new(Tickets::default());
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", tcp.local_addr().unwrap());
    let router = drover::http::router_with_tickets(
        "/unused".into(),
        "manual-token".into(),
        19792,
        tickets.clone(),
    );
    let server = tokio::spawn(async move {
        axum::serve(tcp, router).await.unwrap();
    });
    let client = reqwest::Client::new();
    let sign_in = || async {
        let response = client
            .post(format!("{base}/api/login"))
            .json(&serde_json::json!({"token":"manual-token"}))
            .send()
            .await
            .unwrap();
        let cookie = response.headers()["set-cookie"].to_str().unwrap();
        cookie.split(';').next().unwrap().to_owned()
    };
    let post = |path: &str, cookie: &str| {
        client
            .post(format!("{base}{path}"))
            .header("cookie", cookie)
            .send()
    };
    let status = |path: &'static str, cookie: String| {
        let reply = post(path, &cookie);
        async move { reply.await.unwrap().status().as_u16() }
    };
    let (first, second) = (sign_in().await, sign_in().await);
    assert_eq!(status("/api/session/activity", first.clone()).await, 200);
    let signed_out = post("/api/logout", &first).await.unwrap();
    assert_eq!(signed_out.status(), 200);
    let cleared = signed_out.headers()["set-cookie"].to_str().unwrap();
    assert!(cleared.starts_with("drover_session_19792=; "));
    assert!(cleared.ends_with("; Max-Age=0"));
    assert_eq!(status("/api/session/activity", first.clone()).await, 401);
    assert_eq!(status("/api/logout", first).await, 401);
    assert_eq!(status("/api/session/activity", second.clone()).await, 200);
    let third = sign_in().await;
    let unused = tickets.mint();
    assert_eq!(status("/api/logout-all", third.clone()).await, 200);
    for cookie in [second, third] {
        assert_eq!(status("/api/session/activity", cookie).await, 401);
    }
    assert!(!tickets.redeem(&unused));
    server.abort();
}
