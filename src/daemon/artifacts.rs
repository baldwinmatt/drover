use super::*;

#[cfg(test)]
mod tests;

/// One lock per artifact so concurrent opens cannot start duplicate sessions.
fn markview_open_lock(artifact: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        std::sync::OnceLock::new();
    LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(artifact.to_string())
        .or_default()
        .clone()
}

/// Reviews whose exit code this process is still waiting to read.
fn markview_waiters() -> &'static Mutex<HashSet<String>> {
    static WAITERS: std::sync::OnceLock<Mutex<HashSet<String>>> = std::sync::OnceLock::new();
    WAITERS.get_or_init(Default::default)
}

impl Hub {
    pub(super) fn artifact_response(&self) -> Response {
        let (artifact_data, contexts, maps, work) = {
            let s = self.store.lock().unwrap();
            (
                s.data.artifact_data.clone(),
                s.artifact_map_contexts(),
                s.data.planning.maps.clone(),
                crate::work::work_items(&s.data),
            )
        };
        let mut map_associations = crate::artifacts::ArtifactMapAssociations::new();
        for context in contexts {
            // Use the same verified binding as source operations. A cached host label
            // cannot carry a map across a rebind, session change or checkout edit.
            let Ok(current) = self.source_binding(
                &context.host,
                context.checkout.clone(),
                context.path.clone(),
            ) else {
                continue;
            };
            if let Some(map) = maps.iter().find(|m| {
                m.project_id == context.project_id
                    && m.archive.is_none()
                    && m.unavailable.is_none()
                    && crate::planning::same_source_host(&m.source, &current)
                    && m.source.checkout == current.checkout
                    && m.source.herdr_session == current.herdr_session
                    && m.location_binding.as_deref() == Some(context.path.as_str())
                    && m.snapshot
                        .as_ref()
                        .is_some_and(|snapshot| snapshot.location == context.path)
            }) {
                map_associations
                    .entry(context.artifact_id)
                    .or_default()
                    .insert(context.project_id, map.id.clone());
            }
        }
        let mut artifact_data = artifact_data;
        for session in &mut artifact_data.markview.sessions {
            *session = session.public();
        }
        Response::Artifacts {
            ok: true,
            artifact_data,
            work,
            map_associations,
        }
    }
    fn markview_log_dir(&self) -> std::path::PathBuf {
        self.settings.lock().unwrap().state_dir.join("markview")
    }
    /// Open an owned Markview session for a local file artifact, reusing a
    /// verified live one. Every start re-verifies the source and its root.
    pub(super) async fn open_markview(
        self: &Arc<Self>,
        artifact_id: &str,
        review: bool,
    ) -> Result<(crate::artifacts::MarkviewSession, bool)> {
        use crate::artifacts::{self as av, MarkviewKind};
        let kind = if review {
            MarkviewKind::Review
        } else {
            MarkviewKind::Serve
        };
        let (artifact, host, path) = {
            let store = self.store.lock().unwrap();
            let (host, path) = store.markview_source(artifact_id)?;
            let id = store
                .canonical_artifact_id(artifact_id)
                .context("unknown artifact")?;
            (id, host, path)
        };
        if host != crate::state::LOCAL_HOST {
            return self
                .open_remote_markview(artifact, host, path, review)
                .await;
        }
        // One open per artifact at a time: resolve, spawn and record stay serial.
        let _serial = markview_open_lock(&artifact).lock_owned().await;
        let guard = {
            let settings = self.settings.lock().unwrap();
            av::RootGuard::from_environment(&settings.state_dir, &settings.config_dir)
        };
        let target = tokio::task::spawn_blocking(move || av::markview_target(&host, &path, &guard))
            .await
            .context("source check failed")??;
        let bin = av::markview_binary();
        {
            let bin = bin.clone();
            tokio::task::spawn_blocking(move || av::markview_probe(&bin, review))
                .await
                .context("Markview probe failed")??;
        }
        let root = target.root.to_string_lossy().into_owned();
        let location = target.target.to_string_lossy().into_owned();
        // Reuse a verified session; stop any that no longer match this source.
        let existing: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .markview_sessions()
            .iter()
            .filter(|s| {
                s.running()
                    && s.artifact_id == artifact
                    && s.kind == kind
                    && s.host == crate::state::LOCAL_HOST
            })
            .cloned()
            .collect();
        for session in existing {
            let same = session.kind == kind
                && session.target == location
                && session.root == root
                && session.collection == target.collection;
            let checked = {
                let session = session.clone();
                tokio::task::spawn_blocking(move || {
                    (
                        av::check_markview_process(&session),
                        av::markview_port_open(session.port),
                    )
                })
                .await?
            };
            match checked {
                (av::ProcessCheck::Match, true) if same => {
                    self.store.lock().unwrap().markview_touch(&session.id)?;
                    let session = self
                        .store
                        .lock()
                        .unwrap()
                        .markview_session(&session.id)
                        .context("session ended")?;
                    return Ok((session, true));
                }
                (av::ProcessCheck::Match, _) => {
                    // Either the source changed or the listener is dead: replace it.
                    let stale = session.clone();
                    if let Err(e) =
                        tokio::task::spawn_blocking(move || av::stop_markview_process(&stale))
                            .await?
                    {
                        // Only a process that is not ours may be forgotten; otherwise keep the
                        // record and do not start a second server beside it.
                        if !e.record_may_end() {
                            anyhow::bail!("Could not stop the stale Markview session: {e}");
                        }
                    }
                    self.store.lock().unwrap().markview_end(
                        &session.id,
                        "source changed or listener lost",
                        None,
                    )?;
                }
                (av::ProcessCheck::Gone, _) => {
                    self.store
                        .lock()
                        .unwrap()
                        .markview_end(&session.id, "exited", None)?;
                }
                (av::ProcessCheck::Mismatch(why), _) => {
                    self.store
                        .lock()
                        .unwrap()
                        .markview_end(&session.id, &why, None)?;
                }
                (av::ProcessCheck::Unknown(why), _) => {
                    anyhow::bail!("Could not verify the existing Markview session: {why}. Try again in a moment.")
                }
            }
        }
        let comments = {
            let root = target.root.clone();
            tokio::task::spawn_blocking(move || av::prepare_comment_store(&root)).await?
        };
        if review {
            if let Some(why) = &comments.read_only {
                anyhow::bail!("Review needs to save comments, but {why}. Make the directory writable, or open it read-only instead.");
            }
        }
        let annotate = comments.read_only.is_none();
        let mut notice = comments
            .read_only
            .as_ref()
            .map(|why| format!("Read-only session: {why}."));
        if comments.created {
            self.store.lock().unwrap().markview_note_created(&root)?;
        }
        let created_before = self.store.lock().unwrap().markview_created_dir(&root);
        if comments.created || (created_before && annotate) {
            notice = Some(format!(
                "Comments are saved in {root}/.markview, which Drover created. Drover never deletes it."
            ));
        }
        let id = format!("mv_{}", crate::random_hex(6));
        let port = av::markview_free_port()?;
        let args = av::markview_args(kind, &target, annotate, port);
        let log_dir = self.markview_log_dir();
        let now = crate::state::now_ms();
        let mut session = av::MarkviewSession {
            id: id.clone(),
            artifact_id: artifact,
            kind,
            root,
            target: location,
            collection: target.collection,
            annotate,
            read_only: !annotate,
            notice,
            port,
            pid: 0,
            process: None,
            started_ms: now,
            last_used_ms: now,
            ended_ms: None,
            ended_reason: None,
            verdict: None,
            output: None,
            host: crate::state::LOCAL_HOST.into(),
            forward: None,
        };
        let (pid, child) = match kind {
            MarkviewKind::Serve => {
                let (bin, log_dir) = (bin.clone(), log_dir.clone());
                let pid =
                    tokio::task::spawn_blocking(move || av::start_serve(&bin, &log_dir, &args))
                        .await
                        .context("Markview start failed")??;
                (pid, None)
            }
            MarkviewKind::Review => {
                {
                    use std::os::unix::fs::DirBuilderExt;
                    std::fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(&log_dir)
                        .context("cannot create the Markview log directory")?;
                }
                let output = log_dir.join(format!("review-{id}.out"));
                let file = {
                    use std::os::unix::fs::OpenOptionsExt;
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .mode(0o600)
                        .open(&output)
                        .context("cannot create review output")?
                };
                let mut command = tokio::process::Command::new(&bin);
                command
                    .args(&args)
                    .current_dir(&log_dir)
                    .stdin(std::process::Stdio::null())
                    .stdout(file)
                    .stderr(std::process::Stdio::null())
                    .process_group(0);
                let child = command
                    .spawn()
                    .map_err(|e| anyhow::anyhow!("Markview did not start: {e}"))?;
                session.output = Some(output.to_string_lossy().into_owned());
                (
                    child.id().context("Markview exited immediately")?,
                    Some(child),
                )
            }
        };
        session.pid = pid;
        // The recorded start identity is what every later stop verifies; without it, fail.
        for attempt in 0..2 {
            session.process = crate::process_identity::ProcessIdentity::read(pid).ok();
            if session.process.is_some() {
                break;
            }
            if attempt == 0 {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
        if session.process.is_none() {
            av::kill_unfinished_start(pid);
            anyhow::bail!("Markview started, but Drover could not record its process identity, so it was stopped. Try again.");
        }
        let ready = tokio::task::spawn_blocking({
            let session = session.clone();
            move || {
                if !av::wait_for_port(session.port, Duration::from_secs(5)) {
                    return Err("not ready");
                }
                if !av::listener_is_loopback_only(session.port) {
                    return Err("not loopback");
                }
                match av::check_markview_process(&session) {
                    av::ProcessCheck::Match => Ok(()),
                    _ => Err("unverified"),
                }
            }
        })
        .await?;
        if let Err(problem) = ready {
            av::kill_unfinished_start(pid);
            if problem == "not loopback" {
                anyhow::bail!("Markview is reachable beyond this machine's loopback address, so Drover stopped it and handed out no link.");
            }
            if problem == "unverified" {
                anyhow::bail!("Markview started with a command line Drover could not verify against the expected flags, port and target, so it was stopped.");
            }
            let log = std::fs::read_to_string(av::markview_log_path(&log_dir, port))
                .or_else(|_| std::fs::read_to_string(session.output.clone().unwrap_or_default()))
                .unwrap_or_default();
            anyhow::bail!(
                "Markview started but did not answer on port {port}. {}",
                av::bounded_text(log.trim())
            );
        }
        self.store
            .lock()
            .unwrap()
            .markview_record(session.clone(), comments.created)?;
        if let Some(mut child) = child {
            let hub = self.clone();
            let (bin, id, target) = (bin, session.id.clone(), target.target.clone());
            let output = session.output.clone().unwrap_or_default();
            markview_waiters().lock().unwrap().insert(id.clone());
            tokio::spawn(async move {
                use std::os::unix::process::ExitStatusExt;
                // A signal is a negative code so it can never approve.
                let code = child
                    .wait()
                    .await
                    .ok()
                    .and_then(|s| s.code().or_else(|| s.signal().map(|n| -n)));
                let verdict = tokio::task::spawn_blocking(move || {
                    let stdout = std::fs::read_to_string(&output).unwrap_or_default();
                    av::review_verdict(&stdout, code, || av::markview_annotations(&bin, &target))
                })
                .await;
                if let Ok(verdict) = verdict {
                    let _ = hub.store.lock().unwrap().markview_end(
                        &id,
                        "review finished",
                        Some(verdict),
                    );
                }
                markview_waiters().lock().unwrap().remove(&id);
            });
        }
        Ok((session, false))
    }
    /// The owner declared (DROVER_BROWSER_ON_HUB=1) that their browser runs on the hub
    /// machine, so the hub starts the same-port forward itself. Hub reachability is never
    /// inferred as browser reachability: without this, Drover only shows the command.
    fn browser_on_hub() -> bool {
        matches!(
            std::env::var("DROVER_BROWSER_ON_HUB").ok().as_deref(),
            Some("1") | Some("true")
        )
    }
    fn remote_markview_error(host: &str, e: crate::herdr::HerdrError) -> anyhow::Error {
        match e.kind.as_str() {
            "host_unreachable" | "link_lost" => anyhow::anyhow!(
                "Host {host} is not reachable ({}), so Markview was not changed there. Restore the connection and try again.",
                e.message
            ),
            "spoke_unsupported" => anyhow::anyhow!(
                "{}. Upgrade Drover on host {host} to open Markview sessions there.",
                e.message
            ),
            _ => anyhow::anyhow!("{}", e.message),
        }
    }
    fn remote_link(&self, host: &str) -> Result<Arc<crate::host::Link>> {
        self.remotes
            .lock()
            .unwrap()
            .get(host)
            .cloned()
            .with_context(|| format!("Host {host} is not configured on this hub"))
    }
    /// Open an owned Markview session on a managed host through its spoke, then make it
    /// reachable from the owner's browser machine on the same port number.
    async fn open_remote_markview(
        self: &Arc<Self>,
        artifact: String,
        host: String,
        path: String,
        review: bool,
    ) -> Result<(crate::artifacts::MarkviewSession, bool)> {
        use crate::artifacts::{self as av, MarkviewKind};
        let kind = if review {
            MarkviewKind::Review
        } else {
            MarkviewKind::Serve
        };
        let link = self.remote_link(&host)?;
        anyhow::ensure!(
            link.is_connected(),
            "Host {host} is not connected, so Markview cannot start there. Restore the connection, then open it again."
        );
        let _serial = markview_open_lock(&artifact).lock_owned().await;
        let existing = self
            .store
            .lock()
            .unwrap()
            .markview_sessions()
            .iter()
            .find(|s| s.running() && s.artifact_id == artifact && s.kind == kind && s.host == host)
            .cloned();
        let on_hub = Self::browser_on_hub();
        let id = format!("mv_{}", crate::random_hex(6));
        let mut opened = None;
        for attempt in 0..5 {
            // The hub is the browser machine: pick a port free here, and let the spoke
            // refuse it if it is taken there. Otherwise the spoke picks one free on its host.
            let port = if on_hub {
                Some(av::markview_free_port()?)
            } else {
                None
            };
            match link
                .markview_open(&path, review, port, &id, existing.clone())
                .await
            {
                Ok(o) => {
                    opened = Some(o);
                    break;
                }
                Err(e) if e.kind == "port_in_use" && attempt < 4 => continue,
                Err(e) => return Err(Self::remote_markview_error(&host, e)),
            }
        }
        let opened = opened.context("no free port found for the same-port forward")?;
        let mut session = opened.session;
        let reused_id = existing.as_ref().map(|e| e.id.as_str());
        let expected_id = if opened.reused {
            reused_id
        } else {
            Some(id.as_str())
        };
        anyhow::ensure!(
            opened.reused == (reused_id == Some(session.id.as_str()))
                && Some(session.id.as_str()) == expected_id
                && session.kind == kind
                && av::spoke_session_sane(&session),
            "Host {host} returned a Markview session that does not match the request, so Drover ignored it."
        );
        // The old record goes only when the spoke confirms its process is stopped or gone,
        // and only after its own forward is stopped; otherwise it stays so a later stop can run.
        if let Some(old) = existing
            .as_ref()
            .filter(|_| !opened.reused && opened.old_ended)
        {
            match self.stop_session_forward(old).await {
                Ok(()) => {
                    self.store.lock().unwrap().markview_end(
                        &old.id,
                        "source changed or listener lost",
                        None,
                    )?;
                }
                Err(why) => eprintln!(
                    "Markview forward of replaced session {} was not stopped: {why}; its record is kept",
                    old.id
                ),
            }
        }
        if opened.reused {
            let mut store = self.store.lock().unwrap();
            store.markview_touch(&session.id)?;
            session = store
                .markview_session(&session.id)
                .context("session ended")?;
        } else {
            let now = crate::state::now_ms();
            session.host = host.clone();
            session.artifact_id = artifact.clone();
            session.started_ms = now;
            session.last_used_ms = now;
            session.forward = None;
            let created_before = self
                .store
                .lock()
                .unwrap()
                .markview_created_dir(&av::created_key(&host, &session.root));
            if !opened.created_dir && created_before && session.annotate {
                session.notice = Some(format!(
                    "Comments are saved in {}/.markview, which Drover created. Drover never deletes it.",
                    session.root
                ));
            }
            let recorded = self
                .store
                .lock()
                .unwrap()
                .markview_record(session.clone(), opened.created_dir);
            if let Err(e) = recorded {
                // Never leave a process on the source host that no record can stop.
                let _ = link.markview_stop(&session).await;
                return Err(e);
            }
        }
        // The session already has a record, so a forward problem is a warning on the card,
        // never a failed open; an old forward that could not be stopped keeps its record.
        let forward = match self.ensure_forward(&link, &session, on_hub).await {
            Ok(forward) => forward,
            Err(e) => {
                let mut kept = session.forward.clone().unwrap_or_else(|| {
                    av::forward_note("failed", &link.cfg.target, session.port, "")
                });
                kept.detail = av::bounded_text(&format!(
                    "The session is open on {host}, but its forward could not be set up: {e:#}. Open it again, or run the command below on your browser machine."
                ));
                kept
            }
        };
        self.store
            .lock()
            .unwrap()
            .markview_set_forward(&session.id, Some(forward.clone()))?;
        session.forward = Some(forward);
        Ok((session, opened.reused))
    }
    /// The same-port path from the owner's browser machine. When the hub is that machine
    /// it starts `ssh -L` and records its PID; otherwise it only describes the command.
    async fn ensure_forward(
        &self,
        link: &Arc<crate::host::Link>,
        session: &crate::artifacts::MarkviewSession,
        on_hub: bool,
    ) -> Result<crate::artifacts::MarkviewForward> {
        use crate::artifacts as av;
        let (target, port) = (link.cfg.target.clone(), session.port);
        if !on_hub {
            // A forward this hub started earlier must be stopped, through its recorded
            // identity and exact argv, before its record is replaced by a command note.
            if let Err(why) = self.stop_session_forward(session).await {
                anyhow::bail!("could not stop the earlier forward: {why}");
            }
            return Ok(av::forward_note(
                "command",
                &target,
                port,
                format!(
                    "Run this on the machine where your browser runs, then open http://127.0.0.1:{port}/. Use the same port number at both ends: a different local port loads a read-only page. Drover cannot tell whether that machine can reach {} from here."
                    , link.cfg.target
                ),
            ));
        }
        if let Some(previous) = session
            .forward
            .clone()
            .filter(|f| f.state == "running" && f.pid > 0)
        {
            let probe = previous.clone();
            let (check, open) = tokio::task::spawn_blocking(move || {
                (
                    av::check_forward_process(&probe),
                    av::markview_port_open(probe.port),
                )
            })
            .await?;
            if check == av::ProcessCheck::Match && open {
                return Ok(previous);
            }
            let stale = previous.clone();
            match tokio::task::spawn_blocking(move || av::stop_forward(&stale)).await? {
                Err(e) if !e.record_may_end() => {
                    anyhow::bail!("could not stop the stale forward: {e}")
                }
                _ => {}
            }
        }
        let ssh_bin = link.cfg.ssh_bin.clone();
        if ssh_bin.chars().any(char::is_whitespace) {
            return Ok(av::forward_note(
                "failed",
                &target,
                port,
                "The configured ssh program has whitespace in its path, so Drover cannot verify the forward it would start. Run the command below yourself.",
            ));
        }
        // Under the same-machine test fixture the source host's own listener shares this
        // loopback; no real deployment sets this.
        let ignore = std::env::var_os("DROVER_TEST_REMOTE_SHARES_LOOPBACK").map(|_| session.pid);
        if let Some(reason) =
            tokio::task::spawn_blocking(move || av::port_conflict(port, ignore)).await?
        {
            return Ok(av::forward_note("port_mismatch", &target, port, reason));
        }
        let args = av::forward_args(&target, port);
        let mut child = match tokio::process::Command::new(&ssh_bin)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                return Ok(av::forward_note(
                    "failed",
                    &target,
                    port,
                    format!("Could not run {ssh_bin}: {e}. Run the command below yourself."),
                ))
            }
        };
        let Some(pid) = child.id() else {
            return Ok(av::forward_note(
                "failed",
                &target,
                port,
                "ssh exited immediately.",
            ));
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        let mut problem = None;
        let mut listening: Option<std::time::Instant> = None;
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                problem = Some(if av::port_is_free(port) {
                    ("failed", format!("ssh exited ({status}) before the forward was ready. Check the host's SSH access, or run the command below yourself."))
                } else {
                    ("port_mismatch", format!("Read-only page: ssh could not take port {port} on this machine ({status}), so the browser cannot reach Markview on the same port number. Free the port and open it again."))
                });
                break;
            }
            // An open port alone proves nothing: ssh binds its listener only after it has
            // connected, and another program may already hold the port. The listener must
            // belong to the spawned PID. Where the platform cannot say (no lsof), the
            // pre-spawn check and a grace period are the only evidence; that residual
            // window is documented.
            if av::markview_port_open(port) {
                let settled = *listening.get_or_insert_with(std::time::Instant::now);
                let proof =
                    tokio::task::spawn_blocking(move || av::listener_proof(port, pid, ignore))
                        .await?;
                match proof {
                    av::Proof::Owned => break,
                    av::Proof::Foreign => {
                        av::kill_unfinished_start(pid);
                        problem = Some(("port_mismatch", format!("Read-only page: another program holds port {port} on this machine, so the browser cannot reach Markview through the forward on the same port number. Free the port and open it again.")));
                        break;
                    }
                    // A slow listener lookup can outlast ssh. The loop head classifies an exit.
                    av::Proof::Unproven
                        if settled.elapsed() >= Duration::from_millis(400)
                            && matches!(child.try_wait(), Ok(None)) =>
                    {
                        break
                    }
                    _ => {}
                }
            }
            if std::time::Instant::now() >= deadline {
                av::kill_unfinished_start(pid);
                problem = Some(("failed", format!("ssh did not open port {port} on this machine in time, so Drover stopped it. Run the command below yourself.")));
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if let Some((state, detail)) = problem {
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            return Ok(av::forward_note(state, &target, port, detail));
        }
        // Reap it whenever it exits; the recorded identity, not this handle, guards signals.
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        let mut forward = av::forward_note(
            "running",
            &target,
            port,
            format!("Drover started this forward from the hub machine; it stops with the session. It assumes your browser runs on the hub machine: open http://127.0.0.1:{port}/ there."),
        );
        forward.ssh_bin = ssh_bin;
        forward.args = args;
        forward.pid = pid;
        forward.process = crate::process_identity::ProcessIdentity::read(pid).ok();
        let verify = forward.clone();
        let verified = forward.process.is_some()
            && tokio::task::spawn_blocking(move || av::check_forward_process(&verify)).await?
                == av::ProcessCheck::Match;
        if !verified {
            av::kill_unfinished_start(pid);
            return Ok(av::forward_note(
                "failed",
                &target,
                port,
                "Drover could not verify the forward's process identity and command line, so it stopped it. Run the command below yourself.",
            ));
        }
        Ok(forward)
    }
    /// Stop the hub-started forward of a session, if it still verifies as Drover's own.
    async fn stop_session_forward(
        &self,
        session: &crate::artifacts::MarkviewSession,
    ) -> std::result::Result<(), String> {
        let Some(forward) = session.forward.clone().filter(|f| f.pid > 0) else {
            return Ok(());
        };
        match tokio::task::spawn_blocking(move || crate::artifacts::stop_forward(&forward)).await {
            Ok(Ok(_)) => Ok(()),
            // Alive but not ours: nothing was signaled and there is nothing left to own.
            Ok(Err(e)) if e.record_may_end() => Ok(()),
            Ok(Err(e)) => Err(e.to_string()),
            Err(e) => Err(e.to_string()),
        }
    }
    async fn stop_remote_markview(&self, session: crate::artifacts::MarkviewSession) -> Result<()> {
        let link = self.remote_link(&session.host)?;
        let outcome = link
            .markview_stop(&session)
            .await
            .map_err(|e| Self::remote_markview_error(&session.host, e))?;
        let reason = match outcome.as_str() {
            "stopped" => "stopped by owner",
            "gone" => "exited",
            _ => "process no longer verified",
        };
        // Keep the record if the forward cannot be verified, so a retry can still stop it.
        if let Err(why) = self.stop_session_forward(&session).await {
            anyhow::bail!("The session stopped, but its forward could not be verified: {why}; Drover did not signal it. Try again.");
        }
        self.store
            .lock()
            .unwrap()
            .markview_end(&session.id, reason, None)?;
        if outcome == "mismatch" {
            anyhow::bail!(
                "The process on {} is not the recorded Markview session; Drover did not signal it",
                session.host
            );
        }
        Ok(())
    }
    /// Remote sessions: the spoke verifies the process; the hub only ends records and forwards.
    async fn remote_markview_sweep(self: &Arc<Self>, session: crate::artifacts::MarkviewSession) {
        use crate::artifacts as av;
        let idle = std::env::var("DROVER_MARKVIEW_IDLE_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|s| s * 1000)
            .unwrap_or(av::MARKVIEW_IDLE_MS);
        let Ok(link) = self.remote_link(&session.host) else {
            return;
        };
        if !link.is_connected() {
            // Nothing can be verified or stopped now; keep the record for later.
            return;
        }
        let Ok(check) = link.markview_check(&session).await else {
            return;
        };
        let ended = match check.state.as_str() {
            "gone" | "mismatch" => {
                if self.stop_session_forward(&session).await.is_err() {
                    return;
                }
                let reason = if check.state == "gone" {
                    "exited".to_string()
                } else {
                    check.detail.clone()
                };
                self.store
                    .lock()
                    .unwrap()
                    .markview_end(&session.id, &reason, check.verdict)
            }
            // A review waiting for a person is never idle-stopped.
            "match"
                if session.kind == av::MarkviewKind::Serve
                    && crate::state::now_ms().saturating_sub(session.last_used_ms) >= idle =>
            {
                match link.markview_stop(&session).await {
                    Ok(_) => {}
                    Err(e) => {
                        eprintln!(
                            "Markview idle stop on {} will retry: {}",
                            session.host, e.message
                        );
                        return;
                    }
                }
                if let Err(why) = self.stop_session_forward(&session).await {
                    eprintln!("Markview forward stop will retry: {why}");
                    return;
                }
                self.store.lock().unwrap().markview_end(
                    &session.id,
                    "stopped after the idle timeout",
                    None,
                )
            }
            "match" => {
                self.note_lost_forward(&session, &link).await;
                return;
            }
            _ => return,
        };
        if let Err(e) = ended {
            eprintln!("Markview session bookkeeping failed: {e:#}");
        }
    }
    /// A hub-started forward that died, or no longer verifies as Drover's, is shown as
    /// failed with the command to run. It is never signaled or restarted silently.
    async fn note_lost_forward(
        &self,
        session: &crate::artifacts::MarkviewSession,
        link: &Arc<crate::host::Link>,
    ) {
        use crate::artifacts as av;
        let Some(forward) = session
            .forward
            .clone()
            .filter(|f| f.state == "running" && f.pid > 0)
        else {
            return;
        };
        let probe = forward.clone();
        let Ok(check) =
            tokio::task::spawn_blocking(move || av::check_forward_process(&probe)).await
        else {
            return;
        };
        if matches!(
            check,
            av::ProcessCheck::Match | av::ProcessCheck::Unknown(_)
        ) {
            return;
        }
        let note = av::forward_note(
            "failed",
            &link.cfg.target,
            forward.port,
            format!(
                "Forward lost: the ssh forward on port {} is no longer running, so the browser cannot reach Markview and the page is unreachable or read-only. Open it again to rebuild it, or run the command below on your browser machine.",
                forward.port
            ),
        );
        if let Err(e) = self
            .store
            .lock()
            .unwrap()
            .markview_set_forward(&session.id, Some(note))
        {
            eprintln!("Markview forward state could not be saved: {e:#}");
        }
    }
    pub(super) async fn stop_markview(&self, session_id: &str) -> Result<()> {
        let session = self
            .store
            .lock()
            .unwrap()
            .markview_session(session_id)
            .context("unknown Markview session")?;
        if session.host != crate::state::LOCAL_HOST {
            return self.stop_remote_markview(session).await;
        }
        let stopping = session.clone();
        let outcome =
            tokio::task::spawn_blocking(move || crate::artifacts::stop_markview_process(&stopping))
                .await?;
        let reason = match &outcome {
            Ok(true) => "stopped by owner",
            Ok(false) => "exited",
            // Unverified or still running: keep the record so it can be stopped later.
            Err(e) if !e.record_may_end() => return Err(anyhow::anyhow!("{e}")),
            Err(_) => "process no longer verified",
        };
        self.store
            .lock()
            .unwrap()
            .markview_end(session_id, reason, None)?;
        outcome.map(|_| ()).map_err(|e| anyhow::anyhow!("{e}"))
    }
    /// End sessions whose process left, no longer verifies, or has been idle too long.
    pub(super) async fn markview_sweep(self: &Arc<Self>) {
        use crate::artifacts as av;
        let idle = std::env::var("DROVER_MARKVIEW_IDLE_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|s| s * 1000)
            .unwrap_or(av::MARKVIEW_IDLE_MS);
        let sessions: Vec<_> = self
            .store
            .lock()
            .unwrap()
            .markview_sessions()
            .iter()
            .filter(|s| s.running())
            .cloned()
            .collect();
        for session in sessions.iter().filter(|s| s.host != av::LOCAL_HOST) {
            self.remote_markview_sweep(session.clone()).await;
        }
        for session in sessions.into_iter().filter(|s| s.host == av::LOCAL_HOST) {
            let checked = {
                let session = session.clone();
                tokio::task::spawn_blocking(move || av::check_markview_process(&session)).await
            };
            let Ok(checked) = checked else { continue };
            let tracked = markview_waiters().lock().unwrap().contains(&session.id);
            let result = match checked {
                av::ProcessCheck::Gone if tracked => continue,
                av::ProcessCheck::Unknown(_) => continue,
                av::ProcessCheck::Gone => {
                    // A review that outlived the hub: its exit code is lost.
                    let verdict = if session.kind == av::MarkviewKind::Review {
                        let session = session.clone();
                        tokio::task::spawn_blocking(move || {
                            let stdout = session
                                .output
                                .as_deref()
                                .and_then(|p| std::fs::read_to_string(p).ok())
                                .unwrap_or_default();
                            av::review_verdict(&stdout, None, || {
                                av::markview_annotations(
                                    &av::markview_binary(),
                                    Path::new(&session.target),
                                )
                            })
                        })
                        .await
                        .ok()
                    } else {
                        None
                    };
                    self.store
                        .lock()
                        .unwrap()
                        .markview_end(&session.id, "exited", verdict)
                }
                av::ProcessCheck::Mismatch(why) => {
                    self.store
                        .lock()
                        .unwrap()
                        .markview_end(&session.id, &why, None)
                }
                // A review waiting for a person is never idle-stopped: stopping it would
                // discard the verdict. Ordinary sessions count from the last open or reuse.
                av::ProcessCheck::Match
                    if session.kind == av::MarkviewKind::Serve
                        && crate::state::now_ms().saturating_sub(session.last_used_ms) >= idle =>
                {
                    let stopping = session.clone();
                    let stopped =
                        tokio::task::spawn_blocking(move || av::stop_markview_process(&stopping))
                            .await;
                    match stopped {
                        Ok(Err(e)) if !e.record_may_end() => {
                            // Not verified or still alive: keep the record and retry next sweep.
                            eprintln!("Markview idle stop will retry: {e}");
                            continue;
                        }
                        Err(_) => continue,
                        _ => {}
                    }
                    self.store.lock().unwrap().markview_end(
                        &session.id,
                        "stopped after the idle timeout",
                        None,
                    )
                }
                av::ProcessCheck::Match => continue,
            };
            if let Err(e) = result {
                eprintln!("Markview session bookkeeping failed: {e:#}");
            }
        }
    }
    pub(super) async fn prepare_artifact(
        &self,
        reference: crate::artifacts::ArtifactReference,
        group: Option<crate::artifacts::ArtifactGroup>,
    ) -> Result<crate::artifacts::PreparedArtifact> {
        let data = self.store.lock().unwrap().data.artifact_data.clone();
        crate::bounded_filesystem(Duration::from_secs(10), move || {
            crate::artifacts::PreparedArtifact::read(&data, reference, group)
        })
        .await
        .context("artifact filesystem preflight failed")?
    }
    pub(super) async fn artifact_map_location(
        &self,
        artifact: &str,
        project: &str,
    ) -> Result<(String, String, String)> {
        let (host, path, checkout) = {
            let s = self.store.lock().unwrap();
            let id = s
                .canonical_artifact_id(artifact)
                .context("unknown artifact")?;
            let a = s
                .data
                .artifact_data
                .artifacts
                .iter()
                .find(|a| a.id == id)
                .unwrap();
            anyhow::ensure!(
                a.classification.effective() == crate::artifacts::ArtifactType::Map,
                "artifact is not classified as a map"
            );
            let crate::artifacts::ArtifactIdentity::File { host, path } = &a.identity else {
                anyhow::bail!("artifact file identity is not verified")
            };
            let checkout = s
                .data
                .projects
                .iter()
                .find(|p| p.id == project)
                .context("unknown project")?
                .checkouts
                .get(host)
                .context("configure project checkout on this host first")?
                .clone();
            (host.clone(), path.clone(), checkout)
        };
        let source = self.source_binding(&host, checkout.clone(), path.clone())?;
        let reply = self
            .source_call(
                &source,
                crate::planning::SourceOperation::LocateArtifact {
                    checkout: checkout.clone(),
                    path,
                },
            )
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        Ok((
            host,
            checkout,
            reply
                .artifact_path
                .context("source did not resolve an artifact path")?,
        ))
    }
    pub(super) async fn register_artifact_map(
        &self,
        artifact: &str,
        project: &str,
        expected_checkout: &str,
        relative: &str,
    ) -> Result<crate::planning::TrackedMap> {
        let (resolved_host, resolved_checkout, resolved_path) =
            self.artifact_map_location(artifact, project).await?;
        anyhow::ensure!(
            resolved_checkout == expected_checkout && resolved_path == relative,
            "artifact or checkout changed; review registration again"
        );
        let (host, absolute, checkout, ws) = {
            let s = self.store.lock().unwrap();
            let id = s
                .canonical_artifact_id(artifact)
                .context("unknown artifact")?;
            let a = s
                .data
                .artifact_data
                .artifacts
                .iter()
                .find(|a| a.id == id)
                .unwrap();
            anyhow::ensure!(
                a.classification.effective() == crate::artifacts::ArtifactType::Map,
                "artifact is not classified as a map"
            );
            let crate::artifacts::ArtifactIdentity::File { host, path } = &a.identity else {
                anyhow::bail!("map file identity is unverified")
            };
            let checkout = s
                .data
                .projects
                .iter()
                .find(|p| p.id == project)
                .context("unknown project")?
                .checkouts
                .get(host)
                .context("configure project checkout on this host first")?
                .clone();
            anyhow::ensure!(
                checkout == expected_checkout,
                "checkout changed; review registration again"
            );
            crate::planning::relative(relative)?;
            anyhow::ensure!(
                host == &resolved_host,
                "artifact host changed; review registration again"
            );
            let attached = s.data.artifact_data.attachments.iter().any(|x| {
                x.artifact_id == id
                    && x.active
                    && x.scope
                        .attribution(&s.data)
                        .is_ok_and(|(p, _)| p == project)
            });
            anyhow::ensure!(attached, "artifact is not attached to this project");
            (
                host.clone(),
                path.clone(),
                checkout,
                s.data.planning.project_workstreams.get(project).cloned(),
            )
        };
        self.register_map_checked(
            None,
            project,
            &host,
            relative,
            ws.as_deref(),
            Some((&checkout, &absolute)),
        )
        .await
    }
}
