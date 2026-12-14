use super::*;
use crate::daemon::test_support::hub;

#[tokio::test]
async fn state_and_socket_locks_keep_their_own_failure_wording() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let held = super::lock_state_directory(&state, "hub.lock", "hub daemon").unwrap();
    let again = super::lock_state_directory(&state, "hub.lock", "hub daemon").unwrap_err();
    assert_eq!(
        again.to_string(),
        format!("a hub daemon is already using {}", state.display())
    );
    drop(held);
    super::lock_state_directory(&state, "hub.lock", "hub daemon").unwrap();
    std::os::unix::fs::symlink(dir.path().join("elsewhere"), state.join("planted.lock")).unwrap();
    let planted = super::lock_state_directory(&state, "planted.lock", "hub daemon").unwrap_err();
    assert!(
        planted
            .to_string()
            .starts_with("opening hub daemon state lock "),
        "{planted:#}"
    );

    let socket = dir.path().join("hub.sock");
    let bound = super::bind_role(&socket, "spoke").unwrap();
    let again = super::bind_role(&socket, "spoke").unwrap_err();
    assert!(
        again
            .to_string()
            .starts_with("a spoke is already listening on "),
        "{again:#}"
    );
    drop(bound);
    let planted = dir.path().join("planted.sock");
    std::os::unix::fs::symlink(
        dir.path().join("elsewhere"),
        dir.path().join(".drover-planted.sock.lock"),
    )
    .unwrap();
    let refused = super::bind_role(&planted, "spoke").unwrap_err();
    assert!(
        refused.to_string().starts_with("opening socket lock "),
        "{refused:#}"
    );
}

#[tokio::test]
async fn oversized_request_is_rejected_before_contacting_the_daemon() {
    let result = call(
        Path::new("/nonexistent-drover-line-limit.sock"),
        &serde_json::json!({"op":"create_project","name":"x".repeat(1 << 20)}),
    )
    .await
    .unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["error"], "request line exceeds 1048576 bytes");
}

#[tokio::test]
async fn daemon_disconnect_during_reply_reports_uncertain_outcome() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = dir.path().join("hub.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    for reply in [b"".as_slice(), b"{\"ok\":tr"] {
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            stream.read_line(&mut request).await.unwrap();
            stream.get_mut().write_all(reply).await.unwrap();
        };
        let (result, ()) = tokio::join!(call(&socket, &Request::Overview), server);
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("closed the connection before replying"),
            "{error}"
        );
        assert!(error.contains("may not have been applied"), "{error}");
    }
}

#[tokio::test]
async fn concurrent_binds_cannot_replace_the_winner() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = dir.path().join("hub.sock");
    let ready = std::sync::Barrier::new(2);
    let runtime = tokio::runtime::Handle::current();
    let results = std::thread::scope(|threads| {
        let bind = || {
            let _runtime = runtime.enter();
            super::bind_with(
                &socket,
                "hub daemon",
                "",
                |_| Ok(()),
                || {
                    ready.wait();
                },
            )
        };
        let first = threads.spawn(bind);
        let second = threads.spawn(bind);
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(
        results.iter().filter(|result| result.is_ok()).count(),
        1,
        "{results:?}"
    );
    // The loser's private staging directory must not outlive it.
    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["hub.sock"], "staging debris");
    let winner = results.into_iter().find_map(|result| result.ok()).unwrap();
    let client = tokio::net::UnixStream::connect(&socket).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), winner.accept())
        .await
        .unwrap()
        .unwrap();
    drop(client);
}

#[test]
fn answer_wait_deadline_includes_transport_grace() {
    let wait = serde_json::json!({"op":"wait_answer","wait_ms":45000});
    let nested = serde_json::json!({"op":"agent","request":wait});
    assert_eq!(call_deadline(&wait), Duration::from_secs(75));
    assert_eq!(call_deadline(&nested), Duration::from_secs(75));
    assert_eq!(
        call_deadline(&serde_json::json!({"op":"overview"})),
        Duration::from_secs(30)
    );
    // F2b #20: compound source operations outlast their 70 s timeout chains.
    for op in [
        "resolve_map_decision",
        "launch_source",
        "register_artifact_map",
    ] {
        assert!(
            call_deadline(&serde_json::json!({"op":op})) >= Duration::from_secs(75),
            "{op}"
        );
    }
}

/// A daemon that answers one request after `delay` of (paused) time.
async fn slow_daemon(socket: &Path, delay: Duration) -> tokio::task::JoinHandle<()> {
    let listener = UnixListener::bind(socket).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        tokio::time::sleep(delay).await;
        let _ = reader.get_mut().write_all(b"{\"ok\":true}\n").await;
    })
}

#[tokio::test(start_paused = true)]
async fn call_gives_up_at_its_deadline_and_says_the_request_may_still_complete() {
    // F2b #32/#20: the flat deadline applies to ordinary requests only.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = dir.path().join("slow.sock");
    let _server = slow_daemon(&socket, Duration::from_secs(40)).await;
    let error = call(&socket, &serde_json::json!({"op":"overview"}))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("may still complete"),
        "{error:#}"
    );
}

#[tokio::test(start_paused = true)]
async fn call_waits_out_a_long_answer_wait_and_a_compound_source_operation() {
    // F2b #32/#20: a flat 30 s call() would cut these off.
    for request in [
        serde_json::json!({"op":"wait_answer","wait_ms":45000}),
        serde_json::json!({"op":"resolve_map_decision"}),
    ] {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("slow.sock");
        let _server = slow_daemon(&socket, Duration::from_secs(50)).await;
        let reply = call(&socket, &request).await.unwrap();
        assert_eq!(reply["ok"], true, "{request}");
    }
}

#[tokio::test]
async fn nested_remote_answer_wait_receives_the_daemon_reply() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = dir.path().join("wait.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        reader
            .get_mut()
            .write_all(b"{\"ok\":true}\n")
            .await
            .unwrap();
    });
    let result = call(&socket, &serde_json::json!({"op":"agent", "token":"capability", "request":{"op":"wait_answer", "wait_ms":45000}})).await;
    server.abort();
    assert_eq!(result.unwrap()["ok"], true);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn binding_preserves_a_live_socket_with_a_full_backlog() {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let path = dir.path().join("hub.sock");
    let live = bind(&path).unwrap();
    // SAFETY: listen adjusts the backlog of the valid listener.
    assert_eq!(unsafe { libc::listen(live.as_raw_fd(), 1) }, 0);
    let original = std::fs::metadata(&path).unwrap().ino();
    let mut queued = Vec::new();
    for _ in 0..8 {
        match std::os::unix::net::UnixStream::connect(&path) {
            Ok(client) => queued.push(client),
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => break,
            Err(error) => panic!("unexpected backlog error: {error}"),
        }
    }
    assert!(queued.len() < 8, "the socket backlog did not fill");
    let conflict = bind(&path);
    assert!(
        conflict.is_err(),
        "a full backlog must not make a live socket replaceable"
    );
    assert_eq!(std::fs::metadata(&path).unwrap().ino(), original);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn overlong_staging_socket_error_names_the_requested_socket() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let parent = root.join("x".repeat(96 - root.as_os_str().len()));
    std::fs::create_dir(&parent).unwrap();
    let path = parent.join("s");
    assert_eq!(path.as_os_str().len(), 99);
    let error = bind(&path).unwrap_err();
    let detail = format!("{error:#}");
    assert!(
        detail.contains("staging socket path is too long"),
        "{detail}"
    );
    assert!(detail.contains(path.to_str().unwrap()), "{detail}");
}

#[tokio::test]
async fn binding_refuses_a_short_alias_for_an_overlong_canonical_socket() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let long = dir.path().join("a".repeat(110));
    std::fs::create_dir(&long).unwrap();
    let alias = dir.path().join("short");
    std::os::unix::fs::symlink(&long, &alias).unwrap();
    let result = bind(&alias.join("hub.sock"));
    assert!(
        result.is_err(),
        "canonical MCP socket address cannot fit sockaddr_un"
    );
    assert!(result
        .err()
        .unwrap()
        .to_string()
        .contains("shorter --state-dir"));
    assert!(!long.join("hub.sock").exists());
}

/// `bind` after a lease was dropped. Another test's child can sit between
/// fork and exec holding copies of the lease flock and listener fds (every
/// fd we open is CLOEXEC, so this ends at exec), which makes a released
/// lease look live. Retry only that transient refusal, bounded.
fn bind_settled(path: &Path) -> Result<BoundSocket> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match bind(path) {
            Err(error)
                if error.to_string().contains("already listening")
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            result => return result,
        }
    }
}

/// `bind_with` for a socket whose previous listener was dropped, retrying the
/// same transient refusal as [`bind_settled`].
fn rebind_with_identity(socket: &Path, previous: &str) -> Result<tokio::net::UnixListener> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match super::bind_with(socket, "hub daemon", previous, |_| Ok(()), || {}) {
            Err(error)
                if error.to_string().contains("already listening")
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            result => return result,
        }
    }
}

#[tokio::test]
async fn binding_refuses_live_and_stale_unleased_sockets_with_recovery_steps() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = dir.path().join("hub.sock");
    let live = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let original = std::fs::symlink_metadata(&socket).unwrap().ino();
    let assert_refused = || {
        let error = bind(&socket).unwrap_err().to_string();
        assert!(error.contains("stop the old hub daemon"), "{error}");
        assert!(error.contains("remove the socket"), "{error}");
        assert_eq!(std::fs::symlink_metadata(&socket).unwrap().ino(), original);
    };
    assert_refused();
    let _client = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    live.accept().unwrap();
    drop(live);
    assert_refused();
    std::fs::remove_file(&socket).unwrap();
    drop(bind_settled(&socket).unwrap());
    std::fs::remove_file(&socket).unwrap();
    let later_legacy = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let error = bind_settled(&socket).unwrap_err().to_string();
    assert!(error.contains("Unleased socket"), "{error}");
    let _client = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    later_legacy.accept().unwrap();
}

#[tokio::test]
async fn a_leased_socket_stays_ours_after_chmod_or_a_crash_before_the_lease_write() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = dir.path().join("hub.sock");
    drop(bind(&socket).unwrap());
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o660)).unwrap();
    std::fs::hard_link(&socket, dir.path().join("extra")).unwrap();
    std::fs::remove_file(dir.path().join("extra")).unwrap();
    drop(
        bind_settled(&socket)
            .expect("our own stale socket must be replaced after a metadata change"),
    );
    // A kill after publication but before the lease write leaves the lease
    // naming the identity recorded before publication.
    std::fs::remove_file(&socket).unwrap();
    let mut recorded = String::new();
    let listener = super::bind_with(
        &socket,
        "hub daemon",
        "",
        |identity| {
            recorded = identity.to_owned();
            Ok(())
        },
        || {},
    )
    .unwrap();
    drop(listener);
    drop(
        rebind_with_identity(&socket, &recorded)
            .expect("socket published before the lease write must still be recognised"),
    );
}

#[tokio::test]
async fn a_changed_device_number_does_not_strand_our_own_stale_socket() {
    // F2b #3: a remount renumbers st_dev; the lease must still match.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = dir.path().join("hub.sock");
    let lease = dir.path().join(".drover-hub.sock.lock");
    drop(bind(&socket).unwrap());
    let recorded = std::fs::read_to_string(&lease).unwrap();
    assert_eq!(
        recorded.split(':').count(),
        3,
        "no device number: {recorded}"
    );
    // A lease written by the earlier build carried a (now different) device.
    std::fs::write(&lease, format!("987654321:{recorded}")).unwrap();
    drop(bind_settled(&socket).expect("a legacy four-field lease must still be recognised"));
    // And a modern lease survives whatever the device number does.
    drop(bind_settled(&socket).expect("a three-field lease is recognised"));
}

#[tokio::test]
async fn the_lease_identity_is_durable_before_the_socket_is_published() {
    // F2b #32: restoring record-after-publish brings back "Unleased socket".
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = dir.path().join("hub.sock");
    let recorded = std::cell::Cell::new(false);
    let listener = super::bind_with(
        &socket,
        "hub daemon",
        "",
        |_| {
            recorded.set(true);
            Ok(())
        },
        || {
            assert!(
                recorded.get(),
                "identity must be recorded before publication"
            );
            assert!(!socket.exists(), "socket must not exist before publication");
        },
    )
    .unwrap();
    assert!(socket.exists());
    drop(listener);
    // A failed lease write must publish nothing and leave no staging debris.
    std::fs::remove_file(&socket).unwrap();
    let failed = super::bind_with(
        &socket,
        "hub daemon",
        "",
        |_| anyhow::bail!("disk full"),
        || panic!("must not publish after a failed lease write"),
    );
    assert!(failed.is_err());
    assert!(!socket.exists());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(leftovers.is_empty(), "staging debris: {leftovers:?}");
}

#[tokio::test]
async fn a_symlinked_lease_is_refused_not_followed() {
    // F2b #32: O_NOFOLLOW keeps a planted link from being truncated.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = dir.path().join("hub.sock");
    let victim = dir.path().join("victim");
    std::fs::write(&victim, "precious").unwrap();
    std::os::unix::fs::symlink(&victim, dir.path().join(".drover-hub.sock.lock")).unwrap();
    assert!(bind(&socket).is_err());
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
}

#[tokio::test]
async fn binding_preserves_non_socket_paths_and_replaces_only_stale_sockets() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let path = dir.path().join("hub.sock");
    std::fs::write(&path, "precious data").unwrap();
    assert!(bind(&path).is_err(), "regular file must be refused");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "precious data");
    std::fs::remove_file(&path).unwrap();
    let target = dir.path().join("missing");
    symlink(&target, &path).unwrap();
    assert!(bind(&path).is_err(), "dangling symlink must be refused");
    assert_eq!(std::fs::read_link(&path).unwrap(), target);
    std::fs::remove_file(&path).unwrap();
    let live = bind(&path).unwrap();
    assert!(bind(&path).is_err(), "live socket must be refused");
    drop(live);
    let replacement = bind_settled(&path).expect("stale socket was not replaced");
    drop(replacement);
}

#[test]
fn a_state_directory_without_flock_support_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let _fault = crate::startup::FlockFault::inject(libc::ENOLCK);
    let error = lock_state_directory(dir.path(), "test.lock", "hub daemon").unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("the state directory needs a filesystem with flock support"),
        "{message}"
    );
    assert!(message.starts_with("locking hub daemon state directory "));
    assert!(message.contains("--spoke-socket"), "{message}");
}

#[test]
fn writable_state_directory_error_explains_how_to_upgrade() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
    let error = lock_state_directory(dir.path(), "test.lock", "hub").unwrap_err();
    let message = error.to_string();
    assert!(message.contains("0775") && message.contains("chmod go-w"));
}

#[tokio::test]
async fn a_client_that_half_closes_still_receives_its_answer_wait_reply() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let (run_id, qid) = {
        let mut s = hub.store.lock().unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "none").unwrap();
        let q = s.ask_question(&r.id, "Ready?", &[]).unwrap();
        (r.id, q.id)
    };
    let (mut client, server) = UnixStream::pair().unwrap();
    let conn = tokio::spawn(serve_conn(hub.clone(), server));
    let req = Request::WaitAnswer {
        run_id,
        question_id: qid,
        wait_ms: 300,
    };
    let mut line = serde_json::to_vec(&req).unwrap();
    line.push(b'\n');
    client.write_all(&line).await.unwrap();
    client.shutdown().await.unwrap();
    let mut reply = String::new();
    tokio::time::timeout(Duration::from_secs(5), client.read_to_string(&mut reply))
        .await
        .expect("hub never closed")
        .unwrap();
    assert!(
        reply.contains("\"ok\":true"),
        "no reply after half-close: {reply:?}"
    );
    conn.abort();
}

#[tokio::test]
async fn a_client_that_hangs_up_does_not_leave_its_wait_running() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(dir.path());
    let (run_id, qid) = {
        let mut s = hub.store.lock().unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "none").unwrap();
        let q = s.ask_question(&r.id, "Ready?", &[]).unwrap();
        (r.id, q.id)
    };
    let (client, server) = UnixStream::pair().unwrap();
    let conn = tokio::spawn(serve_conn(hub.clone(), server));
    let (_, mut w) = client.into_split();
    let req = Request::WaitAnswer {
        run_id,
        question_id: qid,
        wait_ms: 3_600_000,
    };
    let mut line = serde_json::to_vec(&req).unwrap();
    line.push(b'\n');
    w.write_all(&line).await.unwrap();
    // Let the handler start waiting, then hang up.
    tokio::time::timeout(Duration::from_secs(1), async {
        while hub.active_waits.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("answer wait never registered");
    assert!(!conn.is_finished());
    drop(w);
    tokio::time::timeout(Duration::from_secs(2), conn)
        .await
        .expect("handler kept waiting after the client hung up")
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_millis(200), async {
        while !hub.active_waits.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("abandoned answer wait remained active");
}
