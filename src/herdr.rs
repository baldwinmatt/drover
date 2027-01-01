//! Read-only view of a Herdr session through the public CLI:
//! `herdr --session <name> api snapshot`. Herdr's reserved `default` selector
//! addresses the host's normal (unnamed) instance, not a named session.
//!
//! Herdr's docs do not publish the snapshot's field-by-field schema, so the
//! parser reads only fields documented on pane records (`pane_id`,
//! `terminal_id`, `workspace_id`, `tab_id`, `focused`, `agent_status`) and
//! tolerates their absence. Nothing here writes to Herdr.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pane {
    pub pane_id: String,
    pub workspace_id: Option<String>,
    pub tab_id: Option<String>,
    pub terminal_id: Option<String>,
    pub focused: bool,
    pub agent_status: Option<String>,
    pub agent: Option<String>,
    /// Identity of the agent's conversation, when Herdr reports one.
    pub agent_session: Option<String>,
    pub cwd: Option<String>,
    /// Herdr's counter value at this agent's latest state change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_change_seq: Option<u64>,
    /// The state change that completed the agent's latest turn, present while
    /// that idle transition is current. Herdr records it whether or not anyone
    /// saw the turn run; startup and session changes do not set it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_seq: Option<u64>,
}

/// `HerdrError::kind` of a snapshot that Herdr answered with `server_not_running`.
pub const SERVER_NOT_RUNNING: &str = "server_not_running";

/// The only Herdr access Drover uses on a session other than its current
/// target: `herdr --session <recorded> api snapshot`. It exposes no mutating
/// call, so evidence about a stale run's recorded session cannot change it.
#[derive(Debug, Clone)]
pub struct SnapshotProbe(HerdrClient);

impl SnapshotProbe {
    pub async fn snapshot(&self) -> Result<Vec<Pane>, HerdrError> {
        self.0.panes().await
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HerdrError {
    /// Local command failures use `not_installed`, `unavailable`, `timeout`,
    /// `bad_output`, or `signal` (the Herdr child was killed by a signal).
    /// After tab creation, a timeout, signal, or unreadable reply leaves the
    /// outcome uncertain. `cwd_mismatch`, `agent_pane_busy` and `line_limit`
    /// (Herdr refused an over-long line before queuing any input) establish
    /// that no agent started. Remote errors can carry additional transport kinds.
    pub kind: String,
    pub message: String,
}

impl HerdrError {
    pub(crate) fn new(kind: &str, message: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            message: message.into(),
        }
    }
}

/// The execution endpoint, separate from a pane or agent conversation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HerdrBackend {
    Tui,
    Core,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HerdrTarget {
    pub backend: HerdrBackend,
    pub session: String,
    pub socket: Option<String>,
    pub machine: Option<String>,
}

impl HerdrTarget {
    pub fn tui(session: impl Into<String>) -> Self {
        Self {
            backend: HerdrBackend::Tui,
            session: session.into(),
            socket: None,
            machine: None,
        }
    }

    pub fn ensure_supported(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.backend == HerdrBackend::Tui,
            "Herdr Core execution is unsupported in 0.1.1"
        );
        anyhow::ensure!(
            !self.session.trim().is_empty(),
            "Herdr target has no verified session"
        );
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct HerdrClient {
    pub bin: String,
    pub session: String,
    path: Option<String>,
    pub timeout: Duration,
    #[cfg(test)]
    run_fixture_via_shell: bool,
}

impl HerdrClient {
    pub fn new(bin: impl Into<String>, session: impl Into<String>) -> Self {
        Self {
            bin: bin.into(),
            session: session.into(),
            path: None,
            timeout: Duration::from_secs(5),
            #[cfg(test)]
            run_fixture_via_shell: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture_script(path: &std::path::Path, session: &str) -> Self {
        let mut client = Self::new(path.to_str().unwrap(), session);
        client.run_fixture_via_shell = true;
        // A loaded machine can stall a fake past the real command deadline,
        // which callers rightly report as an unanswered or uncertain command.
        client.timeout = Duration::from_secs(60);
        client
    }

    /// A service uses its captured PATH without mutating the hub's environment.
    pub fn with_path(mut self, path: String) -> Self {
        self.path = Some(path);
        self
    }

    pub(crate) fn environment_path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    pub fn target(&self) -> HerdrTarget {
        HerdrTarget::tui(&self.session)
    }

    /// A read-only probe of another session of this host, with the same binary and PATH.
    pub fn snapshot_probe(&self, session: &str) -> SnapshotProbe {
        let mut client = self.clone();
        client.session = session.to_string();
        SnapshotProbe(client)
    }

    pub async fn panes(&self) -> Result<Vec<Pane>, HerdrError> {
        let out = self.exec(&["api", "snapshot"], self.timeout).await?;
        parse_snapshot(&out)
    }

    /// Create a background tab in `workspace` running a shell in `cwd`.
    /// An error can follow successful tab creation (`bad_output`, `signal`,
    /// `timeout`, or a `cwd_mismatch` whose tab could not be closed), so only
    /// the error `kind` says whether the outcome is certain; see [`HerdrError`].
    pub async fn create_tab(
        &self,
        workspace: &str,
        cwd: &str,
        label: &str,
        env: &[String],
    ) -> Result<NewTab, HerdrError> {
        let mut args = vec![
            "tab",
            "create",
            "--workspace",
            workspace,
            "--cwd",
            cwd,
            "--label",
            label,
            "--no-focus",
        ];
        for value in env {
            args.extend(["--env", value.as_str()]);
        }
        let out = self.exec(&args, self.timeout).await?;
        let (mut tab, actual) = parse_new_tab(&out)?;
        if let Some(actual) = actual.filter(|actual| actual != cwd) {
            let same_directory = crate::filesystem_probe({
                let requested = cwd.to_owned();
                let reported = actual.clone();
                move || Ok(std::fs::canonicalize(requested)? == std::fs::canonicalize(reported)?)
            })
            .await
            .unwrap_or(false);
            if !same_directory {
                let detail = format!(
                    "Herdr opened the tab in {actual:?} instead of {cwd:?}; no agent was started"
                );
                let mut error = HerdrError::new("cwd_mismatch", detail);
                match tab.tab_id.as_deref() {
                    Some(tab_id) => {
                        if let Err(close_error) =
                            self.exec(&["tab", "close", tab_id], self.timeout).await
                        {
                            error.message.push_str(&format!(
                                "; could not close the shell tab: {}; the idle shell pane {} was left open",
                                close_error.message, tab.pane_id
                            ));
                        }
                    }
                    None => error.message.push_str(&format!(
                        "; the idle shell pane {} was left open",
                        tab.pane_id
                    )),
                }
                return Err(error);
            }
        }
        if let (None, Some(tab_id)) = (&tab.terminal_id, &tab.tab_id) {
            if let Ok(panes) = self.panes().await {
                tab.terminal_id = panes.into_iter().find_map(|pane| {
                    if pane.pane_id == tab.pane_id && pane.tab_id.as_ref() == Some(tab_id) {
                        pane.terminal_id
                    } else {
                        None
                    }
                });
            }
        }
        Ok(tab)
    }

    /// Find the pane of a tab by its label, for a `tab create` whose outcome
    /// is unknown. Returns the first match.
    pub async fn find_tab_pane(&self, label: &str) -> Result<Option<NewTab>, HerdrError> {
        let out = self.exec(&["api", "snapshot"], self.timeout).await?;
        Ok(find_tab_pane(&out, label))
    }

    /// Whether this Herdr can create labelled workspaces. A capability probe of
    /// the CLI's own help, never a version comparison. It needs no running server.
    pub async fn probe_workspace_support(&self) -> Result<(), HerdrError> {
        let unsupported = |why: String| HerdrError::new(WORKSPACE_UNSUPPORTED, why);
        let out = match self
            .exec(&["workspace", "create", "--help"], self.timeout)
            .await
        {
            Ok(out) => out,
            Err(e) if e.kind == "unavailable" => {
                return Err(unsupported(format!(
                    "this Herdr has no `workspace create` command ({})",
                    e.message
                )))
            }
            Err(e) => return Err(e),
        };
        let help = String::from_utf8_lossy(&out);
        for flag in ["--cwd", "--label", "--no-focus"] {
            if !help.contains(flag) {
                return Err(unsupported(format!(
                    "`herdr workspace create` does not offer {flag}"
                )));
            }
        }
        Ok(())
    }

    /// Every workspace in the session, with its label, from one snapshot.
    pub async fn workspaces(&self) -> Result<Vec<Workspace>, HerdrError> {
        let out = self.exec(&["api", "snapshot"], self.timeout).await?;
        parse_workspaces(&out)
    }

    /// Create a background workspace labelled `label`. Its root tab is not ours
    /// to use or close. As with [`Self::create_tab`], only the error `kind` says
    /// whether the workspace may exist after a failure.
    pub async fn create_workspace(&self, cwd: &str, label: &str) -> Result<Workspace, HerdrError> {
        // Real Herdr 0.9.5 takes `--label <value>` even when the value starts
        // with `-` (checked in an isolated session), but rejects `--label=<value>`.
        let args = [
            "workspace",
            "create",
            "--cwd",
            cwd,
            "--label",
            label,
            "--no-focus",
        ];
        let out = self.exec(&args, WORKSPACE_CREATE_TIMEOUT).await?;
        parse_new_workspace(&out)
    }

    /// Start `kind` in an existing shell pane and wait for readiness. An
    /// error here is uncertain: the agent may already be running.
    pub async fn start_agent(
        &self,
        name: &str,
        kind: &str,
        pane: &str,
        agent_args: &[String],
        ready_timeout: Duration,
    ) -> Result<(), HerdrError> {
        let ms = ready_timeout.as_millis().to_string();
        let mut args = vec![
            "agent",
            "start",
            name,
            "--kind",
            kind,
            "--pane",
            pane,
            "--timeout",
            &ms,
        ];
        if !agent_args.is_empty() {
            args.push("--");
            args.extend(agent_args.iter().map(String::as_str));
        }
        self.exec(&args, ready_timeout + Duration::from_secs(5))
            .await
            .map(|_| ())
    }

    /// Resume only in the freshly created, same terminal at its measured zsh prompt.
    /// Absolute invocation avoids both startup PATH rewrites and CLI-name lookup.
    pub async fn resume_native(
        &self,
        tab: &NewTab,
        native: &crate::continuation::NativeSession,
        session: &str,
        args: &[String],
    ) -> Result<(), HerdrError> {
        let check = async {
            anyhow::ensure!(
                tab.terminal_id.as_ref().is_some_and(|id| !id.is_empty()),
                "No fresh terminal identity was reported; Resume not sent"
            );
            let panes = self.panes().await.map_err(|e| anyhow::anyhow!(e.message))?;
            let pane = panes
                .iter()
                .find(|p| p.pane_id == tab.pane_id && p.terminal_id == tab.terminal_id)
                .ok_or_else(|| anyhow::anyhow!("Fresh resume terminal changed"))?;
            anyhow::ensure!(
                pane.agent.is_none(),
                "Fresh resume pane already contains an agent"
            );
            let info = self
                .process_info(&tab.pane_id)
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?;
            let pid = info["shell_pid"]
                .as_u64()
                .filter(|p| *p > 0 && *p <= i32::MAX as u64)
                .ok_or_else(|| anyhow::anyhow!("No shell process identity"))?
                as u32;
            let process = crate::process_identity::ProcessIdentity::read(pid)?;
            anyhow::ensure!(
                process.executable == "/bin/zsh"
                    && info["foreground_process_group_id"].as_u64() == Some(process.group as u64),
                "Native resume is measured only at a foreground /bin/zsh prompt"
            );
            process.ensure_foreground_owner()?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        check.map_err(|e| HerdrError::new("resume_refused", format!("Resume not sent: {e:#}")))?;
        let command = crate::continuation::resume_command(native, session, args)
            .map_err(|e| HerdrError::new("resume_refused", format!("Resume not sent: {e:#}")))?;
        self.exec(&["pane", "run", &tab.pane_id, &command], self.timeout)
            .await
            .map(|_| ())
    }

    async fn process_info(&self, pane: &str) -> Result<Value, HerdrError> {
        let bytes = self
            .exec(&["pane", "process-info", "--pane", pane], self.timeout)
            .await?;
        let mut value: Value = serde_json::from_slice(&bytes)
            .map_err(|e| HerdrError::new("bad_reply", format!("unreadable process-info: {e}")))?;
        Ok(value["result"]["process_info"].take())
    }

    /// The process group in the foreground of `pane`'s terminal.
    pub async fn foreground_group(&self, pane: &str) -> Result<Option<u32>, HerdrError> {
        let info = self.process_info(pane).await?;
        Ok(info["foreground_process_group_id"]
            .as_u64()
            .and_then(|group| u32::try_from(group).ok()))
    }

    /// The visible terminal text of the agent in `pane`.
    pub async fn read_agent(&self, pane: &str) -> Result<String, HerdrError> {
        let out = self.exec(&["agent", "read", pane], self.timeout).await?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// What `pane` shows now, at its own size: lines of text whose only escape
    /// sequences are colours and attributes. Reads nothing into the pane.
    pub async fn read_screen(&self, pane: &str) -> Result<String, HerdrError> {
        let args = [
            "pane", "read", pane, "--source", "visible", "--format", "ansi",
        ];
        let out = self.exec(&args, self.timeout).await?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Type `text` into `pane` byte for byte: no Enter and no bracketed paste
    /// unless it carries them. Unlike a resize or a control session, this
    /// leaves the pane's size and attached clients alone.
    pub async fn send_text(&self, pane: &str, text: &str) -> Result<(), HerdrError> {
        // Herdr 0.9.5 reads text such as `--session=x` as its own flag, so a
        // leading pair of dashes is never sent in one argument.
        let split = if text.starts_with("--") { 1 } else { 0 };
        for part in [&text[..split], &text[split..]] {
            if !part.is_empty() {
                self.exec(&["pane", "send-text", pane, part], self.timeout)
                    .await?;
            }
        }
        Ok(())
    }

    /// Whether `cli` is among the processes reading `pane`'s terminal. Herdr
    /// keeps naming a suspended agent in its pane while a shell holds the
    /// foreground, so its snapshot alone does not show who would get input.
    pub async fn cli_in_foreground(&self, pane: &str, cli: &str) -> Result<bool, HerdrError> {
        let info = self.process_info(pane).await?;
        let processes = info["foreground_processes"]
            .as_array()
            .ok_or_else(|| HerdrError::new("bad_reply", "no foreground processes"))?;
        Ok(processes.iter().any(|process| runs_cli(process, cli)))
    }

    /// Type what the owner typed, only while `pane` still holds what
    /// [`crate::verify::pane_identity`] named when its screen was shown, and
    /// `cli` reads its terminal. It runs on the pane's own host because Herdr
    /// cannot send on a condition, so the check and the send stay adjacent.
    /// A `refused` error means nothing was sent.
    pub async fn type_into(
        &self,
        pane: &str,
        cli: &str,
        identity: &str,
        text: &str,
        keys: &[String],
    ) -> Result<(), HerdrError> {
        let (panes, in_foreground) = tokio::join!(self.panes(), self.cli_in_foreground(pane, cli));
        let panes = panes?;
        let runs_cli = panes
            .iter()
            .any(|p| p.pane_id == pane && p.agent.as_deref() == Some(cli));
        if !runs_cli || crate::verify::pane_identity(Some(pane), &panes) != identity {
            return Err(HerdrError::new(
                "refused",
                "refused: the pane or conversation changed",
            ));
        }
        if !in_foreground? {
            return Err(HerdrError::new(
                "refused",
                "refused: the agent CLI is not in the pane's foreground",
            ));
        }
        // Herdr's own message can echo its argv, which holds what was typed.
        let unconfirmed = |e: HerdrError| {
            HerdrError::new(
                &e.kind,
                "Herdr did not confirm the input; it may have been typed",
            )
        };
        if !text.is_empty() {
            self.send_text(pane, text).await.map_err(unconfirmed)?;
        }
        if !keys.is_empty() {
            let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
            self.send_keys(pane, &keys).await.map_err(unconfirmed)?;
        }
        Ok(())
    }

    /// Focus the agent in `pane` in the Herdr UI.
    pub async fn focus_pane(&self, pane: &str) -> Result<(), HerdrError> {
        self.exec(&["agent", "focus", pane], self.timeout)
            .await
            .map(|_| ())
    }

    /// Give the tab `tab_id` a new label. Cosmetic and idempotent: repeating it
    /// is harmless. A label starting with `-` follows `--` so Herdr reads it as text.
    pub async fn rename_tab(&self, tab_id: &str, label: &str) -> Result<(), HerdrError> {
        let mut args = vec!["tab", "rename", tab_id];
        if label.starts_with('-') {
            args.push("--");
        }
        args.push(label);
        self.exec(&args, self.timeout).await.map(|_| ())
    }

    /// Submit a new turn to an already verified idle agent. Never retried here.
    pub async fn prompt(&self, pane: &str, message: &str) -> Result<(), HerdrError> {
        self.exec(&["agent", "prompt", pane, message], self.timeout)
            .await
            .map(|_| ())
    }

    /// Close one pane. Destructive: callers use it only after a verified Exit,
    /// and never retry it.
    pub async fn close_pane(&self, pane: &str) -> Result<(), HerdrError> {
        self.exec(&["pane", "close", pane], self.timeout)
            .await
            .map(|_| ())
    }

    pub async fn send_keys(&self, pane: &str, keys: &[&str]) -> Result<(), HerdrError> {
        let mut args = vec!["agent", "send-keys", pane];
        args.extend(keys);
        self.exec(&args, self.timeout).await.map(|_| ())
    }

    /// Run `herdr --session <session> <args>`; return stdout on success.
    /// Herdr explicitly maps `--session default` to its normal endpoint. Using
    /// that selector also prevents inherited pane targeting from redirecting us.
    async fn exec(&self, args: &[&str], timeout: Duration) -> Result<Vec<u8>, HerdrError> {
        let label = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        let mut cmd = Command::new(&self.bin);
        #[cfg(test)]
        if self.run_fixture_via_shell {
            cmd = Command::new("/bin/sh");
            cmd.arg(&self.bin);
        }
        if let Some(path) = &self.path {
            cmd.env("PATH", path);
        }
        cmd.args(["--session", &self.session])
            .args(args)
            .env_remove("HERDR_SESSION")
            .env_remove("HERDR_SOCKET_PATH")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let out = match tokio::time::timeout(timeout, cmd.output()).await {
            Err(_) => {
                return Err(HerdrError::new(
                    "timeout",
                    format!(
                        "`herdr {label}` for session '{}' timed out after {:?}",
                        self.session, timeout
                    ),
                ))
            }
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(HerdrError::new(
                    "not_installed",
                    format!(
                        "could not run '{}': not found. Install Herdr or pass --herdr-bin",
                        self.bin
                    ),
                ))
            }
            Ok(Err(e)) => {
                return Err(HerdrError::new(
                    "unavailable",
                    format!("could not run '{}': {e}", self.bin),
                ))
            }
            Ok(Ok(out)) => out,
        };
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let detail = &error_message(stderr.trim());
            let line_limit = (args.starts_with(&["agent", "start"])
                || args.starts_with(&["pane", "run"]))
                && is_line_limit_refusal(detail);
            let error_code = serde_json::from_str::<Value>(stderr.trim())
                .ok()
                .and_then(|error| {
                    error
                        .pointer("/error/code")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                });
            let pane_busy = error_code.as_deref() == Some("agent_pane_busy");
            // Herdr's explicit parameter refusal comes before any effect, so it
            // alone proves that no workspace was created.
            let workspace_refused = args.starts_with(&["workspace", "create"])
                && out.status.code().is_some()
                && error_code.as_deref() == Some("invalid_params");
            let not_running = error_code.as_deref() == Some("server_not_running")
                && args.starts_with(&["api", "snapshot"]);
            return Err(HerdrError::new(
                if out.status.code().is_none() {
                    "signal"
                } else if not_running {
                    SERVER_NOT_RUNNING
                } else if workspace_refused {
                    WORKSPACE_REFUSED
                } else if line_limit {
                    "line_limit"
                } else if pane_busy && args.starts_with(&["agent", "start"]) {
                    "agent_pane_busy"
                } else {
                    "unavailable"
                },
                format!(
                    "`herdr {label}` on session '{}' failed (exit {}){}{}",
                    self.session,
                    out.status
                        .code()
                        .map_or("signal".to_string(), |c| c.to_string()),
                    if detail.is_empty() { "" } else { ": " },
                    truncate(detail, 500)
                ),
            ));
        }
        Ok(out.stdout)
    }
}

/// Largest launch line Drover will hand to Herdr. Herdr refuses over 1,024
/// bytes on a canonical-mode terminal; the margin covers quoting differences.
pub const LAUNCH_LINE_BUDGET: usize = 960;

/// Herdr's refusal of an over-long line. Its JSON error code has not been
/// observed, so the message identifies it. Herdr documents that it rejects
/// such input before queuing it, so nothing reached the shell.
pub fn is_line_limit_refusal(message: &str) -> bool {
    message.contains("canonical mode with a") && message.contains("-byte limit")
}

/// Upper-bound estimate of the line `herdr agent start` submits to the shell:
/// the executable name plus each argument, single-quoted when it needs quoting.
pub fn launch_line_len(kind: &str, agent_args: &[String]) -> usize {
    let quoted = |arg: &str| {
        let plain = !arg.is_empty()
            && arg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_./=:,@%+".contains(&b));
        if plain {
            arg.len()
        } else {
            arg.len() + 2 + 3 * arg.matches('\'').count()
        }
    };
    kind.len() + agent_args.iter().map(|a| 1 + quoted(a)).sum::<usize>() + 1
}

/// A CLI is named by its program, or by the script a Node launcher runs.
fn runs_cli(process: &serde_json::Value, cli: &str) -> bool {
    let program = |value: &serde_json::Value| {
        let path = std::path::Path::new(value.as_str()?);
        path.file_name()?.to_str().map(str::to_owned)
    };
    let is_cli = |value| program(value).as_deref() == Some(cli);
    is_cli(&process["argv0"])
        || is_cli(&process["name"])
        || (program(&process["argv0"]).as_deref() == Some("node") && is_cli(&process["argv"][1]))
}

/// The last `count` non-blank lines of `screen`, top first. An input line above
/// them has scrolled away, so it is not the current screen.
fn bottom_lines(screen: &str, count: usize) -> Vec<&str> {
    let mut lines: Vec<_> = screen
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(count)
        .collect();
    lines.reverse();
    lines
}

/// The check that `cli`'s input line is on screen, for the CLIs that Herdr
/// reports as ready before it is. `None` leaves readiness to Herdr.
pub fn input_line_check(cli: &str) -> Option<fn(&str) -> bool> {
    match cli {
        "claude" => Some(shows_claude_composer),
        "codex" => Some(shows_codex_composer),
        "opencode" => Some(shows_opencode_composer),
        _ => None,
    }
}

/// The check that `cli` has lost its server, for the CLIs that then keep typed
/// text on the input line, unsent, while Herdr reports them as ready.
pub fn reconnecting_check(cli: &str) -> Option<fn(&str) -> bool> {
    match cli {
        "codex" => Some(shows_codex_reconnecting),
        _ => None,
    }
}

/// Whether typing into `cli` must wait because it may have lost its server.
/// `read` reads the pane's screen and runs only for a CLI that can be in that
/// state; a screen that cannot be read does not rule it out.
pub async fn input_would_stall(
    cli: &str,
    read: impl std::future::Future<Output = Result<String, HerdrError>>,
) -> bool {
    let Some(reconnecting) = reconnecting_check(cli) else {
        return false;
    };
    !read.await.is_ok_and(|screen| !reconnecting(&screen))
}

/// Codex 0.180.0 shows a status line on the rule above its input line while its
/// app server is gone, and swaps the footer's shortcut hint for `⌃c quit`. Both
/// must be present, so a reply that quotes the status line does not count.
fn shows_codex_reconnecting(screen: &str) -> bool {
    let lines = bottom_lines(screen, usize::MAX);
    let quit_footer = lines
        .last()
        .is_some_and(|line| line.trim_start().starts_with("⌃c quit"));
    quit_footer
        && lines.windows(2).any(|pair| {
            pair[0].starts_with("• Reconnecting to server…") && pair[1].starts_with("──")
        })
}

/// The wait shown while Claude Code's input box holds text that typed input would be
/// appended to.
pub const DRAFT_WAIT: &str =
    "Claude Code's input box already holds text; send or clear it in the pane";
/// The wait shown while Claude Code shows no input box: typed input would go to
/// whatever is there instead. A pane scrolled up or too small to show the box
/// looks the same, so it waits too.
pub const NO_BOX_WAIT: &str =
    "Claude Code shows no input box; close the menu or dialog, scroll down or enlarge the pane";
/// The wait shown while the input box is on screen but keys go elsewhere.
pub const KEYBOARD_ELSEWHERE_WAIT: &str =
    "Claude Code's history search or /btw panel has the keyboard; close it in the pane";
const UNREAD_BOX_WAIT: &str = "Waiting to read Claude Code's input box";

/// Why typing into `cli` must wait for its input box, if it must. `read` reads
/// the pane with its escape sequences and runs only for Claude Code. A screen
/// that cannot be read does not show the box is free, except on a spoke too old
/// to read one at all.
pub async fn input_box_hold(
    cli: &str,
    read: impl std::future::Future<Output = Result<String, HerdrError>>,
) -> Option<&'static str> {
    if cli != "claude" {
        return None;
    }
    match read.await {
        Ok(screen) => claude_send_hold(&screen),
        Err(e) => (e.kind != "spoke_unsupported").then_some(UNREAD_BOX_WAIT),
    }
}

/// True when OpenCode's input box is at the bottom of `screen`: consecutive
/// `┃` side lines. Its bottom edge is not matched, as a theme can leave it
/// undrawn. Herdr reports OpenCode as `idle` while nothing is drawn yet.
fn shows_opencode_composer(screen: &str) -> bool {
    bottom_lines(screen, OPENCODE_COMPOSER_TAIL)
        .windows(2)
        .any(|pair| pair.iter().all(|line| line.trim_start().starts_with('┃')))
}

/// Non-blank lines from the bottom that hold OpenCode's input box: its edge,
/// the hints and the version below it.
const OPENCODE_COMPOSER_TAIL: usize = 8;

/// True when Claude Code's input line is at the bottom of `screen`. Herdr reports
/// its first-run and sign-in screens as `idle` or `done`, so an unrecognised
/// screen counts as not ready.
///
/// The input line is `❯` and a no-break space (trimmed away when empty) between
/// two rules.
fn shows_claude_composer(screen: &str) -> bool {
    let tail = bottom_lines(screen, CLAUDE_COMPOSER_TAIL);
    tail.windows(2).enumerate().any(|(above, pair)| {
        is_claude_rule(pair[0])
            && after_claude_prompt_mark(pair[1]).is_some()
            && tail[above + 2..].iter().any(|line| is_claude_rule(line))
    })
}

/// Why text typed at `screen` would not be submitted by itself, if so.
fn claude_send_hold(screen: &str) -> Option<&'static str> {
    let Some(holds_text) = claude_input_holds_text(screen) else {
        return Some(NO_BOX_WAIT);
    };
    if claude_keyboard_is_elsewhere(screen) {
        return Some(KEYBOARD_ELSEWHERE_WAIT);
    }
    holds_text.then_some(DRAFT_WAIT)
}

/// True for the two screens that keep the input box while keys go elsewhere: the
/// classic renderer's history search, named in the footer below the box, and a
/// focused `/btw` panel, whose own footer offers the way back.
fn claude_keyboard_is_elsewhere(screen: &str) -> bool {
    let lines: Vec<_> = screen.lines().map(|line| split_dim(line).0).collect();
    let side_question_focused = lines.iter().any(|line| {
        line.split('│').skip(1).any(|panel| {
            let panel = panel.trim();
            // A narrow panel cuts the footer short with `…`.
            panel.starts_with("esc to go back · ctrl")
                || (panel.starts_with("esc to go bac") && panel.ends_with('…'))
        })
    });
    let below_box = lines
        .iter()
        .rposition(|line| is_claude_rule(line))
        .map_or(0, |rule| rule + 1);
    // A narrow footer wraps in columns, so the label is rejoined from the first
    // column of each line.
    let footer: String = lines[below_box..]
        .iter()
        .filter_map(|line| line.trim().split("  ").next())
        .flat_map(str::split_whitespace)
        .collect();
    side_question_focused
        || footer.contains("searchprompts:")
        || footer.contains("nomatchingprompt:")
}

/// Whether Claude Code's input box holds text, or `None` when `screen` shows
/// no input box. `screen` carries its colour sequences ([`HerdrClient::read_screen`]):
/// only the dim style tells a placeholder or suggestion from typed text. The box
/// is every line between the last two rules; a long prompt makes it taller than
/// any fixed tail of the screen. In shell mode `!` stands in for `❯`, and
/// anything typed there runs as a command, so it counts as holding text.
pub fn claude_input_holds_text(screen: &str) -> Option<bool> {
    let lines: Vec<_> = screen
        .lines()
        .map(split_dim)
        .filter(|(shown, _)| !shown.trim().is_empty())
        .collect();
    let mut rules = (0..lines.len())
        .rev()
        .filter(|&i| is_claude_rule(&lines[i].0));
    let below = rules.next()?;
    let above = rules.next()?;
    let ((shown, typed), rest) = lines[above + 1..below].split_first()?;
    if shown.starts_with("!\u{a0}") {
        return Some(true);
    }
    after_claude_prompt_mark(shown)?;
    Some(
        after_claude_prompt_mark(typed).is_some_and(|text| !text.trim().is_empty())
            || rest.iter().any(|(_, typed)| !typed.trim().is_empty()),
    )
}

/// `line` without its escape sequences, and the same without its dim text.
fn split_dim(line: &str) -> (String, String) {
    let (mut shown, mut typed) = (String::new(), String::new());
    let mut dim = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            shown.push(c);
            if !dim {
                typed.push(c);
            }
            continue;
        }
        if chars.next() != Some('[') {
            continue;
        }
        let mut params = String::new();
        let end = chars.by_ref().find(|c| {
            let ends = ('@'..='~').contains(c);
            if !ends {
                params.push(*c);
            }
            ends
        });
        if end == Some('m') {
            dim = dim_after(dim, &params);
        }
    }
    (shown, typed)
}

/// Whether text is dim after the SGR sequence `params`, given whether it was.
fn dim_after(mut dim: bool, params: &str) -> bool {
    let mut codes = params.split(';');
    while let Some(code) = codes.next() {
        match code {
            "2" => dim = true,
            "" | "0" | "22" => dim = false,
            // An extended colour's own numbers are not styles.
            "38" | "48" | "58" => {
                let skipped = if codes.next() == Some("5") { 1 } else { 3 };
                codes.by_ref().take(skipped).for_each(drop);
            }
            _ => {}
        }
    }
    dim
}

/// A rule runs to the edge of the pane, its label included, which tells it from
/// a status line that only starts like one.
fn is_claude_rule(line: &str) -> bool {
    line.starts_with("──") && line.trim_end().ends_with('─')
}

/// What follows `❯` on Claude Code's input line. Menus and earlier messages
/// follow it with an ordinary space, so they are not the input line.
fn after_claude_prompt_mark(line: &str) -> Option<&str> {
    let typed = line.strip_prefix('❯')?;
    (typed.is_empty() || typed.starts_with('\u{a0}')).then_some(typed)
}

/// Non-blank lines from the bottom that hold Claude Code's input line: the rules
/// around it, the footer and a status line of several rows.
const CLAUDE_COMPOSER_TAIL: usize = 12;

/// True when Codex's input line is at the bottom of `screen`. Herdr reports
/// Codex's sign-in screens as `idle` just like its input line, so only the
/// screen tells them apart, and an unrecognised one counts as not ready.
///
/// `screen` may start with scrollback, so only its last lines count. A numbered
/// `›` line is a menu's selection, not the input line.
fn shows_codex_composer(screen: &str) -> bool {
    bottom_lines(screen, CODEX_COMPOSER_TAIL)
        .into_iter()
        .filter_map(|line| line.strip_prefix("› "))
        .any(|text| {
            !text
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .starts_with(". ")
        })
}

/// Non-blank lines from the bottom that hold Codex's input line: itself, the
/// rules around it and the footer, with room for a status line.
const CODEX_COMPOSER_TAIL: usize = 8;

/// True when `screen` shows one of Claude Code's trust dialogs, including
/// those only the owner may answer.
pub fn is_trust_dialog(screen: &str) -> bool {
    is_quick_safety_check(screen) || TitledTrustDialog::shown_by(screen).is_some()
}

/// The older dialog, headed "Quick safety check".
fn is_quick_safety_check(screen: &str) -> bool {
    screen.contains("Quick safety check") && screen.contains("Yes, I trust this folder")
}

/// True when `screen` asks to trust a whole repository, not the run's directory.
pub fn is_repository_trust_dialog(screen: &str) -> bool {
    TitledTrustDialog::shown_by(screen).is_some_and(|dialog| dialog.whole_repository)
}

/// Only a visible, selected two-option trust menu is addressable. Unknown layouts
/// fall back to opening the pane. Selection is read before choosing any keys.
pub fn trust_keys(screen: &str, directory: &str, allow: bool) -> Option<Vec<&'static str>> {
    if let Some(dialog) = TitledTrustDialog::shown_by(screen) {
        return dialog.keys(directory, allow);
    }
    quick_safety_check_keys(screen, directory, allow)
}

/// The dialog Claude Code draws from at least 2.1.353: a rule, a "Trust this …?"
/// title, the path on its own, a notice, two options and a footer.
struct TitledTrustDialog<'a> {
    /// The repository form: yes would trust more than the run's directory.
    whole_repository: bool,
    /// Everything after the title.
    body: Vec<&'a str>,
}

impl<'a> TitledTrustDialog<'a> {
    /// Whether the dialog is still up, whatever its footer says by now (a first
    /// Ctrl-C rewrites it). Claude Code's input box draws rules, so a rule
    /// after the title means this one was answered and left in the scrollback.
    fn shown_by(screen: &'a str) -> Option<Self> {
        let is_rule = |line: &str| !line.is_empty() && line.chars().all(|c| c == '─');
        let mut lines: Vec<_> = screen.trim_end().lines().map(str::trim).collect();
        let title = lines
            .iter()
            .rposition(|line| matches!(*line, "Trust this folder?" | "Trust this repository?"))?;
        if !is_rule(lines.get(title.checked_sub(1)?)?) {
            return None;
        }
        let body = lines.split_off(title + 1);
        let open = body.iter().any(|line| line.contains("Yes, I trust this "))
            && !body.iter().any(|line| is_rule(line));
        open.then(|| Self {
            whole_repository: lines[title] == "Trust this repository?",
            body,
        })
    }

    /// Keys only for the folder dialog, exactly as captured, naming `directory`
    /// on one line. A wrapped path is refused: the wrap can swallow a space, so
    /// the screen cannot tell two directories apart.
    fn keys(&self, directory: &str, allow: bool) -> Option<Vec<&'static str>> {
        if self.whole_repository {
            return None;
        }
        let blocks: Vec<_> = self.body.split(|line| line.is_empty()).collect();
        let [[], [path], notice, [first, second], ["enter to confirm · esc to cancel"]] =
            blocks.as_slice()
        else {
            return None;
        };
        if *path != directory
            || !notice
                .join(" ")
                .starts_with("Files here can run code without asking.")
        {
            return None;
        }
        // The only screens answered, as (selected row, row that grants trust).
        let (selected, yes) = match [*first, *second] {
            ["❯ No, exit", "Yes, I trust this folder"] => (0, 1),
            ["No, exit", "❯ Yes, I trust this folder"] => (1, 1),
            ["❯ Yes, I trust this folder", "No, exit"] => (0, 0),
            ["Yes, I trust this folder", "❯ No, exit"] => (1, 0),
            _ => return None,
        };
        Some(menu_keys(selected, if allow { yes } else { 1 - yes }))
    }
}

/// The keys that move a two-option menu from `selected` to `target` and accept it.
fn menu_keys(selected: usize, target: usize) -> Vec<&'static str> {
    match target.cmp(&selected) {
        std::cmp::Ordering::Equal => vec!["enter"],
        std::cmp::Ordering::Less => vec!["up", "enter"],
        std::cmp::Ordering::Greater => vec!["down", "enter"],
    }
}

fn quick_safety_check_keys(
    screen: &str,
    directory: &str,
    allow: bool,
) -> Option<Vec<&'static str>> {
    if !is_quick_safety_check(screen) {
        return None;
    }
    let lines: Vec<_> = screen.lines().map(str::trim).collect();
    // Parse the displayed directory field, not any matching path elsewhere
    // in the screen (for example, a shell command or older transcript).
    let directories: Vec<_> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            if let Some(path) = line.strip_prefix("Directory: ") {
                Some(path.to_owned())
            } else if *line == "Accessing workspace:" {
                let path: String = lines[index + 1..]
                    .iter()
                    .skip_while(|line| line.is_empty())
                    .take_while(|line| {
                        !line.is_empty()
                            && !line.starts_with("Quick safety check")
                            && !line.starts_with(['❯', '>'])
                            && !line.ends_with("No, exit")
                            && !line.ends_with("Yes, I trust this folder")
                    })
                    .copied()
                    .collect();
                Some(path)
            } else {
                None
            }
        })
        .collect();
    if directories != [directory] {
        return None;
    }
    // Echoed shell commands can wrap at a numeric run-ID fragment such as
    // `2668.json`. Only the menu after the actual dialog header contains
    // choices; earlier terminal text must not masquerade as another option.
    let headers: Vec<_> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("Quick safety check"))
        .map(|(index, _)| index)
        .collect();
    let [dialog_start] = headers.as_slice() else {
        return None;
    };
    let mut options = Vec::new();
    for (index, line) in lines.iter().enumerate().skip(dialog_start + 1) {
        let selected = line.starts_with('❯') || line.starts_with('>');
        let text = if selected {
            line.chars().skip(1).collect::<String>()
        } else {
            line.to_string()
        };
        let text = text.trim();
        let numbered = text
            .split_once('.')
            .filter(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        let label = numbered.map_or(text, |(_, label)| label.trim());
        let choice = match label {
            "Yes, I trust this folder" => Some(true),
            "No, exit" => Some(false),
            _ => None,
        };
        if let Some(choice) = choice {
            options.push((index, selected, choice));
        } else if selected || numbered.is_some() {
            return None;
        }
    }
    // The entire menu must be exactly two adjacent known options. Filtering
    // unknown lines before calculating movement would target the wrong row.
    if options.len() != 2 || options[1].0 != options[0].0 + 1 || options[0].2 == options[1].2 {
        return None;
    }
    if let Some(after) = lines.get(options[1].0 + 1) {
        if !after.is_empty()
            && !after.starts_with("Enter to confirm")
            && !after.starts_with("Esc to cancel")
        {
            return None;
        }
    }
    let selected: Vec<_> = options
        .iter()
        .enumerate()
        .filter(|(_, o)| o.1)
        .map(|(i, _)| i)
        .collect();
    if selected.len() != 1 {
        return None;
    }
    let target = options.iter().position(|o| o.2 == allow)?;
    Some(menu_keys(selected[0], target))
}

/// The error kind for a Herdr that cannot create or list labelled workspaces.
pub const WORKSPACE_UNSUPPORTED: &str = "workspace_unsupported";
/// The error kind for a `workspace create` Herdr refused before doing anything.
/// No other create error proves that nothing was created.
pub const WORKSPACE_REFUSED: &str = "workspace_refused";
/// Innermost bound on one `workspace create`: this 10 s < the spoke relay's call
/// timeout in host.rs (20 s) < the hub's settle window in daemon/launch.rs (30 s). Each
/// outer bound must outlast the one inside it; a build-time check in daemon/launch.rs
/// keeps that order.
pub(crate) const WORKSPACE_CREATE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub workspace_id: String,
    pub label: String,
}

/// The marker Drover writes into a workspace label to prove it owns it.
pub fn workspace_marker(token: &str) -> String {
    format!("[drover:{token}]")
}

/// A recognisable label ending in the ownership marker. Names are display
/// text only: brackets are dropped so a name can never forge a marker.
pub fn workspace_label(project: &str, workstream: &str, token: &str) -> String {
    let clean = |name: &str| {
        let cleaned = name
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, '[' | ']'))
            .take(40)
            .collect::<String>();
        match cleaned.trim() {
            "" => "(unnamed)".to_string(),
            name => name.to_string(),
        }
    };
    format!(
        "{} / {} {}",
        clean(project),
        clean(workstream),
        workspace_marker(token)
    )
}

/// The marker must be the last token of the label, as Drover wrote it.
pub fn label_has_marker(label: &str, token: &str) -> bool {
    !token.is_empty() && label.trim_end().ends_with(&workspace_marker(token))
}

fn parse_workspaces(bytes: &[u8]) -> Result<Vec<Workspace>, HerdrError> {
    let v: Value = serde_json::from_slice(bytes)
        .map_err(|e| HerdrError::new("bad_output", format!("snapshot is not JSON: {e}")))?;
    let mut root = v.get("result").unwrap_or(&v);
    if let Some(inner) = root.get("snapshot") {
        root = inner;
    }
    // `workspaces` is a required member of a Herdr session snapshot (Herdr
    // 0.9.5 and its API schema). A snapshot without it is malformed, never an
    // empty session: only an explicit `[]` means no workspaces.
    let Some(list) = root.get("workspaces").and_then(Value::as_array) else {
        return Err(HerdrError::new(
            WORKSPACE_UNSUPPORTED,
            "the Herdr snapshot does not list workspaces",
        ));
    };
    list.iter()
        .map(|w| {
            Ok(Workspace {
                workspace_id: s(w, "workspace_id").ok_or_else(|| {
                    HerdrError::new("bad_output", "a snapshot workspace has no workspace_id")
                })?,
                label: s(w, "label").unwrap_or_default(),
            })
        })
        .collect()
}

fn parse_new_workspace(bytes: &[u8]) -> Result<Workspace, HerdrError> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| {
        HerdrError::new(
            "bad_output",
            format!("workspace create output is not JSON: {e}"),
        )
    })?;
    let root = v.get("result").unwrap_or(&v);
    let workspace = root
        .get("workspace")
        .ok_or_else(|| HerdrError::new("bad_output", "workspace create returned no workspace"))?;
    Ok(Workspace {
        workspace_id: s(workspace, "workspace_id")
            .ok_or_else(|| HerdrError::new("bad_output", "workspace has no workspace_id"))?,
        label: s(workspace, "label").unwrap_or_default(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewTab {
    pub pane_id: String,
    pub terminal_id: Option<String>,
    pub tab_id: Option<String>,
}

fn find_tab_pane(bytes: &[u8], label: &str) -> Option<NewTab> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    let mut root = v.get("result").unwrap_or(&v);
    if let Some(inner) = root.get("snapshot") {
        root = inner;
    }
    let tab_id = root
        .get("tabs")?
        .as_array()?
        .iter()
        .find(|t| s(t, "label").as_deref() == Some(label))
        .and_then(|t| s(t, "tab_id"))?;
    let pane = root
        .get("panes")?
        .as_array()?
        .iter()
        .find(|p| s(p, "tab_id").as_deref() == Some(&tab_id))?;
    Some(NewTab {
        pane_id: s(pane, "pane_id")?,
        terminal_id: s(pane, "terminal_id"),
        tab_id: Some(tab_id),
    })
}

fn parse_new_tab(bytes: &[u8]) -> Result<(NewTab, Option<String>), HerdrError> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| {
        HerdrError::new("bad_output", format!("tab create output is not JSON: {e}"))
    })?;
    let root = v.get("result").unwrap_or(&v);
    let pane = root
        .get("root_pane")
        .ok_or_else(|| HerdrError::new("bad_output", "tab create returned no root_pane"))?;
    Ok((
        NewTab {
            pane_id: s(pane, "pane_id")
                .ok_or_else(|| HerdrError::new("bad_output", "root_pane has no pane_id"))?,
            terminal_id: s(pane, "terminal_id"),
            tab_id: s(pane, "tab_id"),
        },
        s(pane, "cwd"),
    ))
}

/// Herdr reports CLI errors as JSON on stderr; prefer its `error.message`.
fn error_message(stderr: &str) -> String {
    serde_json::from_str::<Value>(stderr)
        .ok()
        .and_then(|v| v.pointer("/error/message")?.as_str().map(str::to_string))
        .unwrap_or_else(|| stderr.to_string())
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// CLI kind as reported by Herdr, independent of the agent instance name.
fn agent_name(v: &Value) -> Option<String> {
    match v {
        Value::String(x) => Some(x.clone()),
        Value::Object(_) => ["agent", "kind"].iter().find_map(|k| s(v, k)),
        _ => None,
    }
}

pub fn parse_snapshot(bytes: &[u8]) -> Result<Vec<Pane>, HerdrError> {
    let bad = |m: &str| HerdrError::new("bad_output", m.to_string());
    let v: Value =
        serde_json::from_slice(bytes).map_err(|e| bad(&format!("snapshot is not JSON: {e}")))?;
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        return Err(HerdrError::new(
            "unavailable",
            format!("Herdr returned an error: {err}"),
        ));
    }
    // Accept either the bare result or the `{"id":..,"result":{..}}` envelope,
    // and a nested `snapshot` object.
    let mut root = v.get("result").unwrap_or(&v);
    if let Some(inner) = root.get("snapshot") {
        root = inner;
    }
    let panes = root
        .get("panes")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("snapshot has no `panes` array"))?;
    let agents = root.get("agents").and_then(Value::as_array);

    let mut out = Vec::new();
    for p in panes {
        let Some(pane_id) = s(p, "pane_id") else {
            continue;
        };
        let listed = agents.and_then(|agents| {
            agents
                .iter()
                .find(|a| s(a, "pane_id").as_deref() == Some(&pane_id))
        });
        let agent = p
            .get("agent")
            .and_then(agent_name)
            .or_else(|| listed.and_then(|a| ["agent", "kind"].iter().find_map(|k| s(a, k))));
        let session_of = |v: &Value| {
            v.get("agent_session")
                .and_then(|a| s(a, "value"))
                .or_else(|| s(v, "agent_session"))
        };
        let agent_session = session_of(p).or_else(|| listed.and_then(session_of));
        let seq = |key| listed.and_then(|a| a.get(key)).and_then(Value::as_u64);
        out.push(Pane {
            state_change_seq: seq("state_change_seq"),
            completion_seq: seq("completion_seq"),
            agent_session,
            cwd: s(p, "cwd"),
            workspace_id: s(p, "workspace_id"),
            tab_id: s(p, "tab_id"),
            terminal_id: s(p, "terminal_id"),
            focused: p.get("focused").and_then(Value::as_bool).unwrap_or(false),
            agent_status: s(p, "agent_status"),
            agent,
            pane_id,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn new_tab_records_terminal_from_the_matching_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        std::fs::write(&bin, r#"#!/bin/sh
shift 2
case "$1 $2" in
  'tab create') echo '{"result":{"root_pane":{"pane_id":"p","tab_id":"new"}}}' ;;
  'api snapshot') echo '{"panes":[{"pane_id":"p","tab_id":"other","terminal_id":"wrong"},{"pane_id":"p","tab_id":"new","terminal_id":"recorded"}]}' ;;
esac
"#).unwrap();
        let client = HerdrClient::fixture_script(&bin, "demo");
        let tab = client.create_tab("w", "/tmp", "new", &[]).await.unwrap();
        assert_eq!(tab.terminal_id.as_deref(), Some("recorded"));
    }

    #[tokio::test]
    async fn shell_fixture_runs_with_a_writable_descriptor_still_open() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, "#!/bin/sh\necho '{{\"panes\":[]}}'").unwrap();
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o700))
            .unwrap();
        let client = HerdrClient::fixture_script(file.path(), "demo");
        assert!(client.panes().await.unwrap().is_empty());
        drop(file);
    }

    #[test]
    fn nested_snapshot_uses_agent_kind_when_pane_agent_is_null() {
        let snapshot = br#"{"id":"fixture","result":{"type":"session_snapshot","snapshot":{
            "panes":[{"pane_id":"w1:p1","terminal_id":"term_a","agent":null}],
            "agents":[{"pane_id":"w1:p1","agent":"claude","name":"run_xyz","agent_session":{"kind":"id","value":"sess"}}]
        }}}"#;
        let panes = parse_snapshot(snapshot).unwrap();
        assert_eq!(panes[0].agent.as_deref(), Some("claude"));
        assert_eq!(panes[0].agent_session.as_deref(), Some("sess"));
    }

    #[test]
    fn parses_enveloped_snapshot() {
        let raw = br#"{"id":"req_1","result":{"type":"session_snapshot",
          "panes":[{"pane_id":"w1:p1","terminal_id":"term_a","workspace_id":"w1","tab_id":"w1:t1","focused":true,"agent_status":"working"},
                   {"pane_id":"w1:p2","focused":false}],
          "agents":[{"pane_id":"w1:p1","agent":"claude","name":"run_fixture","agent_session":{"kind":"id","value":"sess-1"}}]}}"#;
        let panes = parse_snapshot(raw).unwrap();
        assert_eq!(panes.len(), 2);
        assert_eq!(panes[0].agent.as_deref(), Some("claude"));
        assert_eq!(panes[0].agent_status.as_deref(), Some("working"));
        assert_eq!(panes[0].agent_session.as_deref(), Some("sess-1"));
        assert_eq!(panes[1].agent_session, None);
        assert!(panes[0].focused && !panes[1].focused);
    }

    #[test]
    fn line_limit_refusal_is_recognized_by_its_message() {
        let real = "input contains a 1207-byte line but the terminal is in canonical mode with a 1024-byte limit; wait for the shell prompt and retry";
        assert!(is_line_limit_refusal(real));
        assert!(!is_line_limit_refusal("agent is blocked"));
        assert!(!is_line_limit_refusal("input contains a 9-byte line"));
    }

    #[test]
    fn launch_line_estimate_counts_quoting_and_stays_an_upper_bound() {
        let args = vec!["--a".to_string(), "it's here".to_string(), "".to_string()];
        // claude --a 'it'\''s here' '' + newline
        assert_eq!(
            launch_line_len("claude", &args),
            6 + 4 + (9 + 2 + 3 + 1) + 3 + 1
        );
        assert_eq!(launch_line_len("claude", &[]), 7);
    }

    #[tokio::test]
    async fn exec_classifies_only_a_start_refusal_message_as_line_limit() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        std::fs::write(&bin, r#"#!/bin/sh
echo '{"error":{"code":"whatever","message":"input contains a 1207-byte line but the terminal is in canonical mode with a 1024-byte limit; wait for the shell prompt and retry"}}' >&2
exit 1
"#).unwrap();
        let client = HerdrClient::fixture_script(&bin, "demo");
        let err = client
            .start_agent("n", "claude", "w1:p1", &[], Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(err.kind, "line_limit", "{err:?}");
        // The same text from a command that does not start an agent is not a start refusal.
        let err = client.read_agent("w1:p1").await.unwrap_err();
        assert_eq!(err.kind, "unavailable", "{err:?}");
    }

    #[tokio::test]
    async fn exec_keeps_other_start_failures_unclassified() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("herdr");
        std::fs::write(&bin, "#!/bin/sh\necho '{\"error\":{\"code\":\"agent_not_ready\",\"message\":\"agent is blocked\"}}' >&2\nexit 1\n").unwrap();
        let client = HerdrClient::fixture_script(&bin, "demo");
        let err = client
            .start_agent("n", "claude", "w1:p1", &[], Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(err.kind, "unavailable");
    }

    #[test]
    fn extracts_herdr_error_message() {
        let raw = r#"{"id":"cli:api:snapshot","error":{"code":"server_not_running","message":"no herdr server is running"}}"#;
        assert_eq!(error_message(raw), "no herdr server is running");
        assert_eq!(error_message("plain text"), "plain text");
    }

    #[test]
    fn workspace_label_ends_with_the_marker_and_names_cannot_forge_one() {
        let label = workspace_label("Alpha [drover:evil]", "Feature\nrun", "abc123");
        assert_eq!(label, "Alpha drover:evil / Featurerun [drover:abc123]");
        assert!(label_has_marker(&label, "abc123"));
        assert!(!label_has_marker(&label, "evil"));
        assert!(!label_has_marker("no marker", "abc123"));
        assert!(!label_has_marker(&label, ""));
        let long = workspace_label(&"p".repeat(200), &"w".repeat(200), "t");
        assert!(
            long.chars().count() < 100 && long.ends_with("[drover:t]"),
            "{long}"
        );
    }

    #[test]
    fn the_marker_must_be_the_last_token_of_the_label_and_names_get_a_placeholder() {
        assert!(label_has_marker("Alpha / Feature [drover:abc]", "abc"));
        assert!(!label_has_marker("Alpha [drover:abc] / Feature", "abc"));
        assert!(!label_has_marker("Alpha [drover:abc] [other]", "abc"));
        assert_eq!(
            workspace_label("[]", "\n", "t"),
            "(unnamed) / (unnamed) [drover:t]"
        );
    }

    #[test]
    fn parses_snapshot_workspaces_and_a_created_workspace() {
        let snapshot = br#"{"result":{"snapshot":{"workspaces":[{"workspace_id":"w1","label":"A"},{"workspace_id":"w2"}]}}}"#;
        assert_eq!(
            parse_workspaces(snapshot).unwrap(),
            vec![
                Workspace {
                    workspace_id: "w1".into(),
                    label: "A".into()
                },
                Workspace {
                    workspace_id: "w2".into(),
                    label: String::new()
                },
            ]
        );
        // Only an explicit empty list is an empty session.
        assert!(
            parse_workspaces(br#"{"result":{"snapshot":{"workspaces":[]}}}"#)
                .unwrap()
                .is_empty()
        );
        // A snapshot without the list (Herdr marks it required), or with
        // something that is not a list, is malformed and unreadable, never empty.
        for malformed in [
            &br#"{"result":{"snapshot":{"panes":[]}}}"#[..],
            br#"{"result":{"snapshot":{"workspaces":null,"panes":[]}}}"#,
            br#"{"result":{"snapshot":{"workspaces":{},"panes":[]}}}"#,
            br#"{"panes":[]}"#,
            br#"{"result":{"unrelated":true}}"#,
        ] {
            let error = parse_workspaces(malformed).unwrap_err();
            assert_eq!(error.kind, WORKSPACE_UNSUPPORTED, "{malformed:?}");
        }
        assert_eq!(parse_workspaces(b"nope").unwrap_err().kind, "bad_output");
        let created = br#"{"result":{"type":"workspace_created","workspace":{"workspace_id":"w3","label":"L"},"root_pane":{"pane_id":"w3:p1"}}}"#;
        assert_eq!(parse_new_workspace(created).unwrap().workspace_id, "w3");
        assert_eq!(parse_new_workspace(b"{}").unwrap_err().kind, "bad_output");
    }

    #[test]
    fn parses_new_tab() {
        let raw = br#"{"id":"cli:tab:create","result":{"root_pane":{"pane_id":"w1:p2","tab_id":"w1:t2","terminal_id":"term_x"},"type":"tab_created"}}"#;
        let (t, cwd) = parse_new_tab(raw).unwrap();
        assert_eq!(cwd, None);
        assert_eq!(t.pane_id, "w1:p2");
        assert_eq!(t.terminal_id.as_deref(), Some("term_x"));
        assert_eq!(parse_new_tab(b"{}").unwrap_err().kind, "bad_output");
    }

    #[test]
    fn finds_a_tab_pane_by_label() {
        let raw = br#"{"result":{"snapshot":{"tabs":[{"tab_id":"w1:t1","label":"1"},{"tab_id":"w1:t4","label":"claude run_x"}],
          "panes":[{"pane_id":"w1:p1","tab_id":"w1:t1"},{"pane_id":"w1:p4","tab_id":"w1:t4","terminal_id":"term_q"}]}}}"#;
        let t = find_tab_pane(raw, "claude run_x").unwrap();
        assert_eq!(t.pane_id, "w1:p4");
        assert_eq!(t.terminal_id.as_deref(), Some("term_q"));
        assert!(find_tab_pane(raw, "claude run_y").is_none());
    }

    #[test]
    fn only_the_runs_cli_counts_as_reading_the_pane() {
        let process = |argv0: &str, name: &str, script: &str| serde_json::json!({"argv0": argv0, "name": name, "argv": [argv0, script]});
        assert!(runs_cli(&process("claude", "2.1.358", ""), "claude"));
        assert!(runs_cli(
            &process("/usr/bin/node", "node", "/opt/bin/codex"),
            "codex"
        ));
        assert!(!runs_cli(&process("-zsh", "zsh", ""), "claude"));
        assert!(!runs_cli(&process("vim", "vim", "claude"), "claude"));
    }

    /// The dialog as Claude Code 2.1.353 to 2.1.358 drew it, 119 columns wide,
    /// with `path` as the lines under the title.
    fn titled_dialog(title: &str, path: &str, yes: &str) -> String {
        format!(
            "me@host /work % claude\n\n{rule}\n {title}\n\n{path}\n\n Files here can run code without asking. Learn more: https://code.claude.com/docs/en/permissions\n\n ❯ No, exit\n   {yes}\n\n enter to confirm · esc to cancel\n",
            rule = "─".repeat(119),
        )
    }

    fn folder_dialog(path: &str) -> String {
        titled_dialog("Trust this folder?", path, "Yes, I trust this folder")
    }

    #[test]
    fn the_titled_trust_dialog_is_recognised_and_answered() {
        // The issue's screen, under the rule every capture shows above it.
        let screen = folder_dialog(" /path/to/checkout");
        assert!(is_trust_dialog(&screen));
        assert_eq!(
            trust_keys(&screen, "/path/to/checkout", true),
            Some(vec!["down", "enter"])
        );
        assert_eq!(
            trust_keys(&screen, "/path/to/checkout", false),
            Some(vec!["enter"])
        );
        let on_yes = screen
            .replace("❯ No, exit", "  No, exit")
            .replace("  Yes, I trust", "❯ Yes, I trust");
        assert_eq!(
            trust_keys(&on_yes, "/path/to/checkout", true),
            Some(vec!["enter"])
        );
        assert_eq!(
            trust_keys(&on_yes, "/path/to/checkout", false),
            Some(vec!["up", "enter"])
        );
    }

    #[test]
    fn a_wrapped_path_is_recognised_but_never_answered() {
        let head = format!("/work/{}", "a".repeat(109));
        let screen = folder_dialog(&format!(" │ {head}\n │ bc/checkout"));
        assert!(is_trust_dialog(&screen));
        for cwd in [format!("{head}bc/checkout"), format!("{head} bc/checkout")] {
            assert_eq!(trust_keys(&screen, &cwd, true), None, "{cwd}");
        }
    }

    #[test]
    fn a_narrow_pane_wraps_the_notice_and_is_still_answered() {
        let screen = folder_dialog(" /work").replace("without asking. ", "without asking.\n ");
        assert!(trust_keys(&screen, "/work", true).is_some());
    }

    #[test]
    fn an_open_dialog_stays_recognised_when_its_footer_changes() {
        let pressed_once = folder_dialog(" /work")
            .replace("enter to confirm · esc to cancel", "ctrl+c again to exit");
        assert!(is_trust_dialog(&pressed_once));
        assert_eq!(trust_keys(&pressed_once, "/work", true), None);
    }

    #[test]
    fn any_other_titled_layout_gets_no_keys() {
        let good = folder_dialog(" /work");
        assert!(trust_keys(&good, "/work", true).is_some());
        for changed in [
            good.replace("/work\n\n Files", "/work-old\n\n Files"),
            good.replace(
                "Files here can run code without asking.",
                "Files here are safe.",
            ),
            good.replace(
                "\n ❯ No, exit",
                "\n This folder configures hooks.\n\n ❯ No, exit",
            ),
            good.replace("\n   Yes, I trust", "\n   Ask later\n   Yes, I trust"),
            good.replace("❯ No, exit", "  No, exit"),
            good.replace("  Yes, I trust", "❯ Yes, I trust"),
            good.replace('─', " "),
            good.replace("Trust this folder?", "Trust this folder and its parents?"),
        ] {
            assert_eq!(trust_keys(&changed, "/work", true), None, "{changed}");
        }
        // Answered, with the dialog left in the scrollback above the input box.
        let answered = format!("{good}\n{rule}\n❯ \n{rule}\n", rule = "─".repeat(119));
        assert!(!is_trust_dialog(&answered));
        assert_eq!(trust_keys(&answered, "/work", true), None);
    }

    #[test]
    fn a_repository_wide_trust_dialog_is_recognised_but_never_answered() {
        // In a subdirectory, and in a linked worktree.
        for path in [" /repo", " /repo\n Opened from /repo-linked"] {
            let screen = titled_dialog(
                "Trust this repository?",
                path,
                "Yes, I trust this repository",
            );
            assert!(is_trust_dialog(&screen));
            assert!(is_repository_trust_dialog(&screen));
            for directory in ["/repo", "/repo-linked"] {
                assert_eq!(trust_keys(&screen, directory, true), None);
                assert_eq!(trust_keys(&screen, directory, false), None);
            }
        }
    }

    #[test]
    fn claude_s_input_box_is_told_empty_from_holding_text() {
        let rule = "─".repeat(20);
        let screen = |input: &str| {
            format!("❯ An earlier prompt\n  Interrupted\n{rule}\n{input}\n{rule}\n  footer\n")
        };
        assert_eq!(claude_input_holds_text(&screen("❯")), Some(false));
        assert_eq!(claude_input_holds_text(&screen("❯\u{a0}")), Some(false));
        assert_eq!(
            claude_input_holds_text(&screen("❯\u{a0}Write a story")),
            Some(true)
        );
        assert_eq!(
            claude_input_holds_text(&screen("❯\u{a0}\n  second line")),
            Some(true)
        );
        let long = format!("❯\u{a0}first{}", "\n  more".repeat(30));
        assert_eq!(claude_input_holds_text(&screen(&long)), Some(true));
        // As measured on 2.1.358: the placeholder and the mark of shell mode.
        let placeholder = "❯\u{a0}\x1b[0m\x1b[2mTry \"fix lint errors\"\x1b[0m";
        assert_eq!(claude_input_holds_text(&screen(placeholder)), Some(false));
        let coloured = "❯\u{a0}\x1b[0m\x1b[38;2;2;2;2mdraft\x1b[0m";
        assert_eq!(claude_input_holds_text(&screen(coloured)), Some(true));
        let shell = "\x1b[38;2;253;93;177m!\u{a0}\x1b[0m";
        assert_eq!(claude_input_holds_text(&screen(shell)), Some(true));
        assert_eq!(claude_input_holds_text(&screen("❯ 1. Yes")), None);
        assert_eq!(
            claude_input_holds_text("Trust this folder?\n❯ No, exit\n"),
            None
        );
    }

    /// Screens as measured on 2.1.358.
    #[test]
    fn typed_input_waits_unless_claude_s_input_box_has_the_keyboard() {
        let rule = "─".repeat(20);
        let boxed =
            |above: &str, footer: &str| format!("{above}\n{rule}\n❯\u{a0}\n{rule}\n{footer}\n");
        assert_eq!(claude_send_hold(&boxed("⏺ ok", "  ? for shortcuts")), None);
        assert_eq!(
            claude_send_hold(&boxed(
                "⏺ ok",
                "  ⏵⏵ auto mode on · 1 shell · enter to view tasks"
            )),
            None
        );
        // Text that only resembles those screens, in a reply or a status line.
        for ready in [
            boxed("│ Esc │ esc to go back │", "  ? for shortcuts"),
            boxed("⏺ ok", "  branch: fix-search prompts"),
            boxed("⏺ ok", "──── context 40%"),
        ] {
            assert_eq!(claude_send_hold(&ready), None, "{ready}");
        }
        for no_box in [
            String::new(),
            format!(
                "{rule}\n  Search prompts · everywhere\n  ⌕ Filter history…\n  esc to cancel\n"
            ),
            format!("{rule}\n  Select model\n  ❯ 1. Default\n  esc to cancel\n"),
        ] {
            assert_eq!(claude_send_hold(&no_box), Some(NO_BOX_WAIT), "{no_box}");
        }
        let side_question = |footer: &str| {
            boxed(
                &format!("│ ❯ Ask a side question      │\n│   {footer} │"),
                "  ⏵⏵ auto mode on",
            )
        };
        assert_eq!(
            claude_send_hold(&side_question("ctrl+x tab to type here · /btw to hide")),
            None
        );
        for focused in [
            side_question("esc to go back · ctrl+x x to close"),
            side_question("esc to go bac…"),
            boxed(
                "  ⏺ ok          │   esc to go back · ctrl+x x to close",
                "  ⏵⏵ auto mode on",
            ),
            boxed("⏺ ok", "  search prompts:   ⏵⏵ auto mode on"),
            boxed(
                "⏺ ok",
                "  my status line\n  no matching prompt: zz  ⏵⏵ auto mode on",
            ),
            boxed("⏺ ok", "  search    ⏵⏵ auto\n  prompts\n  :"),
        ] {
            assert_eq!(
                claude_send_hold(&focused),
                Some(KEYBOARD_ELSEWHERE_WAIT),
                "{focused}"
            );
        }
    }

    #[test]
    fn only_codex_s_input_line_counts_as_ready_for_a_task() {
        let rule = "─".repeat(20);
        let ready = format!(
            ">_ OpenAI Codex (v0.180.0)\n\n{rule}\n› Ask Codex to do anything\n{rule}\n  ? for shortcuts\n\n"
        );
        assert!(shows_codex_composer(&ready));
        let welcome = "  Welcome to Codex, OpenAI's command-line coding agent\n\n";
        for not_ready in [
            "",
            "> 1. Sign in with ChatGPT\n  2. Sign in with Device Code\n  Press enter to continue",
            "  Finish signing in via your browser\n\n  Press esc to cancel",
            "╭API key───╮\n│Paste or type your API key│\n╰──────────╯\n  Press enter to save",
            "› 1. Update now\n  2. Skip\n  Press enter to continue",
        ] {
            let screen = format!("{welcome}{not_ready}");
            assert!(!shows_codex_composer(&screen), "{screen}");
        }
        // An input line that has scrolled away is not the current screen.
        let scrolled = format!("{ready}{}", "output\n".repeat(CODEX_COMPOSER_TAIL));
        assert!(!shows_codex_composer(&scrolled));
    }

    #[test]
    fn codex_is_reconnecting_only_with_its_status_line_and_quit_footer() {
        let rule = "─".repeat(20);
        let screen = |status: &str, input: &str, footer: &str| {
            format!("{status}\n{rule}\n› {input}\n{rule}\n  model · /work\n  {footer}\n\n")
        };
        let status = "• Reconnecting to server… (1m 08s)";
        for input in ["Ask Codex to do anything", "one\n  two"] {
            assert!(shows_codex_reconnecting(&screen(status, input, "⌃c quit")));
        }
        let ready = "← for agents · ? for shortcuts";
        // A reply that ends by quoting the status line.
        assert!(!shows_codex_reconnecting(&screen(status, "Ask", ready)));
        assert!(!shows_codex_reconnecting(&screen("• Done", "Ask", ready)));
        assert!(!shows_codex_reconnecting(&screen(
            "• Done",
            "Ask",
            "⌃c quit"
        )));
    }

    #[test]
    fn only_opencode_s_input_box_counts_as_ready_for_a_task() {
        let ready = "  ┃\n  ┃  Ask anything…\n  ┃\n  ┃  Build · model\n  ╹▀▀▀▀▀▀\n  /work  ctrl+p commands\n\n  2.4.2\n";
        assert!(shows_opencode_composer(ready));
        assert!(shows_opencode_composer(&ready.replace("╹▀▀▀▀▀▀", "")));
        for not_ready in [
            "",
            "~/work % opencode\nStarting background server...\n",
            "Error: Server process exited with code 1\n~/work %\n",
        ] {
            assert!(!shows_opencode_composer(not_ready), "{not_ready}");
        }
        let scrolled = format!("{ready}{}", "output\n".repeat(OPENCODE_COMPOSER_TAIL));
        assert!(!shows_opencode_composer(&scrolled));
    }

    #[test]
    fn only_claude_code_s_input_line_counts_as_ready_for_a_task() {
        let rule = "─".repeat(20);
        let footer = "  ⏵⏵ auto mode on (shift+tab to cycle)\n                ◐ medium · /effort\n";
        for input in ["❯\u{a0}Try \"fix lint errors\"", "❯"] {
            let screen = format!("Claude Code v2.1.358\n\n{rule}\n{input}\n{rule}\n{footer}");
            assert!(shows_claude_composer(&screen), "{screen}");
            // An input line that has scrolled away is not the current screen.
            let scrolled = format!("{screen}{}", "output\n".repeat(CLAUDE_COMPOSER_TAIL));
            assert!(!shows_claude_composer(&scrolled));
        }
        for not_ready in [
            "",
            " Choose the text style that looks best with your terminal\n ❯ ✔ Auto (match terminal)\n     Dark mode",
            " Select login method:\n\n ❯ 1. Claude account with subscription\n   2. Anthropic Console account",
            " Security notes:\n\n 1. Claude can make mistakes.\n\n Press Enter to continue",
            " Do you want to use this API key?\n\n     Yes\n   ❯ No (recommended)",
            " Trust this folder?\n\n ❯ No, exit\n   Yes, I trust this folder",
        ] {
            let screen = format!("{rule}\n{not_ready}\n");
            assert!(!shows_claude_composer(&screen), "{screen}");
        }
        // A message already sent, and a shell prompt, sit under no rule or use an
        // ordinary space.
        assert!(!shows_claude_composer(&format!(
            "{rule}\n❯ Say hello\n{rule}\n"
        )));
        assert!(!shows_claude_composer(&format!("{rule}\n❯\n  label\n")));
        assert!(!shows_claude_composer("~/project\n❯\n"));
    }

    #[test]
    fn recognises_the_trust_dialog() {
        let shown = "Quick safety check: Is this a project you created?\n ❯ No, exit\n   Yes, I trust this folder";
        assert!(is_trust_dialog(shown));
        assert!(!is_trust_dialog("✳ Claude Code\n❯ "));
        assert!(!is_trust_dialog("Quick safety check"));
    }

    #[test]
    fn trust_selection_is_explicit_and_unknown_layouts_are_refused() {
        let screen =
            "Quick safety check\nDirectory: /work\n ❯ No, exit\n   Yes, I trust this folder";
        assert_eq!(
            trust_keys(screen, "/work", true),
            Some(vec!["down", "enter"])
        );
        assert_eq!(trust_keys(screen, "/work", false), Some(vec!["enter"]));
        let reversed =
            "Quick safety check\nDirectory: /work\n   Yes, I trust this folder\n ❯ No, exit";
        assert_eq!(
            trust_keys(reversed, "/work", true),
            Some(vec!["up", "enter"])
        );
        assert_eq!(
            trust_keys(
                "Quick safety check\nNo, exit\nYes, I trust this folder",
                "/work",
                true
            ),
            None
        );
        assert_eq!(trust_keys("ordinary question", "/work", true), None);
    }

    #[test]
    fn wrapped_launch_echo_cannot_become_a_native_menu_option() {
        let screen = "claude --mcp-config /synthetic/run_1234
2668.json --allowedTools mcp__drover
Accessing workspace:
 /work
Quick safety check
❯ No, exit
Yes, I trust this folder
Enter to confirm";
        assert_eq!(
            trust_keys(screen, "/work", true),
            Some(vec!["down", "enter"])
        );
        assert_eq!(trust_keys(screen, "/work", false), Some(vec!["enter"]));
        let changed = screen.replace("❯ No, exit", "3. Unknown choice\n❯ No, exit");
        assert_eq!(trust_keys(&changed, "/work", true), None);
        assert_eq!(
            trust_keys(&format!("{screen}\nQuick safety check\n"), "/work", true),
            None
        );
    }

    #[test]
    fn trust_menu_rejects_unknown_options_and_directory_prefix_collisions() {
        let screen =
            "Quick safety check\nDirectory: /work\n ❯ No, exit\n   Yes, I trust this folder";
        for extra in ["   Ask later\n", "   2. Ask later\n"] {
            let changed = screen.replace("   Yes,", &format!("{extra}   Yes,"));
            assert_eq!(trust_keys(&changed, "/work", true), None);
        }
        assert_eq!(
            trust_keys(&screen.replace("/work", "/work-old"), "/work", true),
            None
        );
        assert_eq!(
            trust_keys(
                &format!(
                    "/work\n{}",
                    screen.replace("Directory: /work", "Directory: /work-old")
                ),
                "/work",
                true
            ),
            None
        );
        let real = screen.replace("Directory: /work", "Accessing workspace:\n\n /work");
        assert!(trust_keys(&real, "/work", true).is_some());

        assert_eq!(
            trust_keys(&screen.replace("/work", "/work/other"), "/work", true),
            None
        );
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(parse_snapshot(b"nope").unwrap_err().kind, "bad_output");
        assert_eq!(parse_snapshot(b"{\"x\":1}").unwrap_err().kind, "bad_output");
        assert_eq!(
            parse_snapshot(br#"{"error":{"code":"x"}}"#)
                .unwrap_err()
                .kind,
            "unavailable"
        );
    }
}
