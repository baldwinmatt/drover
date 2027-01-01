//! Owner-confirmed continuation. Frozen settings and request identity survive retries.
use crate::herdr::HerdrTarget;
use crate::state::{Run, RunStatus, StateData, Store};
use crate::workflow::EffectiveLaunch;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::path::Path;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Resume,
    LaunchAgain,
}

/// Captured only from the actual process-bound native MCP initialization.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeSession {
    pub identity: crate::run_controls::Identity,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Preview {
    pub action: Action,
    pub run_id: String,
    pub settings: EffectiveLaunch,
    pub target: HerdrTarget,
    pub spoke_id: Option<String>,
    pub exited_ms: Option<u64>,
    pub native_session: Option<NativeSession>,
    pub method: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capability {
    pub enabled: bool,
    pub reason: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct View {
    pub resume: Capability,
    pub launch_again: Capability,
    pub attempts: Vec<Attempt>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Attempt {
    pub request_id: String,
    pub preview: Preview,
    pub result_run_id: String,
    pub at_ms: u64,
    pub previous_pane: Option<String>,
    pub previous_terminal: Option<String>,
    pub previous_completed_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_completion_outcome: Option<crate::state::CompletionOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_completion_identity: Option<crate::state::CompletionIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_ms: Option<u64>,
    pub previous_reported_status: Option<String>,
    pub previous_reported_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_status_parts: Option<Box<crate::state::StatusParts>>,
    #[serde(default)]
    pub observed_closed_ms: Option<u64>,
}

/// Identity-only receipt survives deletion; it cannot resurrect a private launch payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Receipt {
    pub confirmation_hash: String,
    pub result_run_id: String,
}
fn confirmation_hash(expected: &Preview) -> Result<String> {
    Ok(crate::json_sha256_hex(expected)?)
}
pub fn view(data: &StateData, run: &Run) -> View {
    let capability = |action| match preview(data, run, action) {
        Ok(_) => Capability {
            enabled: true,
            reason: match action {
                Action::Resume => "Continues this conversation on the same host".into(),
                Action::LaunchAgain => {
                    "New conversation, linked to previous run; uses its recorded settings".into()
                }
            },
        },
        Err(e) => Capability {
            enabled: false,
            reason: e.to_string(),
        },
    };
    View {
        resume: capability(Action::Resume),
        launch_again: capability(Action::LaunchAgain),
        attempts: run.continuations.clone(),
    }
}

pub fn preview(data: &StateData, run: &Run, action: Action) -> Result<Preview> {
    data.ensure_active_workstream(&run.workstream_id)?;
    ensure!(
        run.archived_ms.is_none(),
        "Restore the archived run before continuing"
    );
    if let Some(crate::planning::RunSource::Commander { map_id, .. }) =
        run.source_preview.as_ref().map(|p| &p.source)
    {
        // A successor would carry the commander's task without its link to the map.
        ensure!(
            action != Action::LaunchAgain,
            "Launch again is unavailable for a build commander; use Start build commander on its map page"
        );
        if let Some(live) = crate::planning::live_commander(data, map_id).filter(|r| r.id != run.id)
        {
            anyhow::bail!(
                "this map already has a live build commander: {} ({}); exit or archive it before resuming this one",
                live.display_name(),
                live.id
            );
        }
    }
    ensure!(
        !matches!(run.status, RunStatus::Launching | RunStatus::Unknown),
        "Reconcile the launch outcome before continuing"
    );
    ensure!(
        !run.controls_unsettled()
            && run.unacknowledged_input_ids().is_empty()
            && !data.unresolved_prompt(&run.id),
        "Reconcile uncertain input before continuing"
    );
    ensure!(
        run.exited_ms.is_some() || run.proven_never_started(),
        "The previous conversation must be confirmed stopped first"
    );
    ensure!(
        !run.continuations.iter().any(|a| a.result_run_id != run.id
            && data.runs.iter().any(|r| r.id == a.result_run_id
                && matches!(r.status, RunStatus::Launching | RunStatus::Unknown))),
        "Reconcile the previous continuation launch before starting another"
    );
    let settings = run.launch.clone().context(
        "This run has no recorded effective launch settings; choose a normal launch explicitly",
    )?;
    ensure!(
        settings.host == run.host
            && settings.cli == run.cli
            && settings.cwd == run.cwd
            && settings.workstream_id == run.workstream_id,
        "Recorded launch identity is inconsistent"
    );
    crate::workflow::supported_cli(&settings.cli)?;
    if let Some(model) = &settings.model {
        crate::workflow::validate_model(&settings.cli, model)?;
    }
    let target = run
        .herdr_target
        .clone()
        .context("No recorded execution target")?;
    target.ensure_supported()?;
    let native_session = if action == Action::Resume {
        ensure!(
            run.status == RunStatus::Running && !run.adopted,
            "No verified launched native conversation to resume"
        );
        ensure!(
            run.host == crate::state::LOCAL_HOST
                && std::env::consts::OS == "macos"
                && matches!(run.cli.as_str(), "claude" | "codex"),
            "Native resume is unverified for this CLI/host"
        );
        let native = run
            .native_session
            .clone()
            .context("No process-verified native session; Resume is unavailable")?;
        let id = &native.identity;
        ensure!(
            id.host == run.host
                && id.spoke_id == run.spoke_id
                && id.target == run.herdr_target
                && id.conversation == run.agent_session
                && id.cli == run.cli
                && id.pane_id == run.pane_id
                && id.terminal_id == run.terminal_id,
            "Native session identity changed"
        );
        let session = id
            .conversation
            .as_deref()
            .context("No known native session ID")?;
        ensure!(
            valid_session(session),
            "Native session ID is not a verified UUID"
        );
        ensure!(
            crate::run_controls::trusted_proof_version(&run.cli, &id.cli_version),
            "Native resume is unverified for this CLI/major version/host"
        );
        executable(&native)?;
        native_not_running(&native)?;
        Some(native)
    } else {
        None
    };
    Ok(Preview {
        action,
        run_id: run.id.clone(),
        settings,
        target,
        spoke_id: run.spoke_id.clone(),
        exited_ms: run.exited_ms,
        native_session,
        method: match action {
            Action::Resume if run.cli == "codex" => "Run the exact recorded native executable with resume <session UUID> and a new Drover MCP bridge; no task is resent. Then send a first message in the pane: Codex reports its conversation only then".into(),
            Action::Resume => "Run the exact recorded native executable with --resume <session UUID> and Drover MCP only; no task is resent".into(),
            Action::LaunchAgain => "Start a new native conversation with the recorded initial task and settings; ticket claims remain with the predecessor".into(),
        },
    })
}
fn valid_session(value: &str) -> bool {
    value.len() == 36
        && value.chars().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}
pub(crate) fn native_not_running(native: &NativeSession) -> Result<()> {
    let old = native
        .identity
        .process
        .as_ref()
        .context("No native process identity")?;
    ensure!(
        old.pid > 0 && old.pid <= i32::MAX as u32,
        "Invalid native process ID"
    );
    match crate::process_identity::ProcessIdentity::read(old.pid) {
        Ok(current) => ensure!(
            current.started != old.started,
            "The original native process is still running; Resume could fork the session"
        ),
        Err(_) => {
            // Signal zero only queries existence; it never signals the process.
            let exists = unsafe { libc::kill(old.pid as i32, 0) };
            ensure!(
                exists == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH),
                "Cannot establish that the original native process exited"
            );
        }
    }
    Ok(())
}
fn executable(native: &NativeSession) -> Result<&str> {
    use std::os::unix::fs::MetadataExt;
    let process = native
        .identity
        .process
        .as_ref()
        .context("Native executable identity is unavailable")?;
    ensure!(
        process.uid == crate::process_identity::ProcessIdentity::current()?.uid
            && Path::new(&process.executable).is_absolute(),
        "Native execution user or executable path changed"
    );
    ensure!(
        process.native_kind() == Some(native.identity.cli.as_str()),
        "Native executable is not the measured CLI"
    );
    let meta = std::fs::metadata(&process.executable)
        .context("Recorded native executable is unavailable")?;
    let image = &process.image;
    ensure!(
        meta.is_file()
            && meta.mode() & 0o111 != 0
            && meta.dev() == image.device
            && meta.ino() == image.inode
            && meta.len() == image.size
            && [meta.mtime(), meta.mtime_nsec()] == image.modified
            && [meta.ctime(), meta.ctime_nsec()] == image.changed,
        "Recorded native executable changed; Resume is disabled"
    );
    Ok(&process.executable)
}
/// The argument by which `cli` names the conversation to resume.
pub(crate) fn resume_selector(cli: &str) -> &'static str {
    if cli == "codex" {
        "resume"
    } else {
        "--resume"
    }
}
/// Quote the exact attested executable and native arguments; never resolve a CLI through PATH.
pub fn resume_command(native: &NativeSession, session: &str, args: &[String]) -> Result<String> {
    ensure!(
        valid_session(session) && native.identity.conversation.as_deref() == Some(session),
        "Native session changed"
    );
    native_not_running(native)?;
    let executable = executable(native)?;
    let cli = native.identity.cli.as_str();
    let mut command = vec![executable];
    let selector = [resume_selector(cli), session];
    // Codex takes a subcommand before its settings; Claude Code takes a flag after them.
    if cli == "codex" {
        command.extend(selector);
        command.extend(args.iter().map(String::as_str));
    } else {
        command.extend(args.iter().map(String::as_str));
        command.extend(selector);
        command.push("--strict-mcp-config");
    }
    Ok(command
        .into_iter()
        .map(crate::cli_auth::quote)
        .collect::<Vec<_>>()
        .join(" "))
}
/// A process witness can prevent a false exit; it never supplies idle or approval state.
pub fn witness_matches(run: &Run) -> bool {
    let Some(witness) = &run.native_session else {
        return false;
    };
    run.host == crate::state::LOCAL_HOST
        && run.exited_ms.is_none()
        && run
            .continuations
            .last()
            .is_some_and(|a| a.preview.action == Action::Resume)
        && witness.identity
            == crate::run_controls::Identity::of(run, witness.identity.cli_version.clone())
                .with_process(witness.identity.process.clone())
}
pub fn process_may_be_alive(run: &Run) -> bool {
    if !witness_matches(run) {
        return false;
    }
    let Some(old) = run
        .native_session
        .as_ref()
        .and_then(|w| w.identity.process.as_ref())
    else {
        return false;
    };
    if old.pid == 0 || old.pid > i32::MAX as u32 {
        return true;
    }
    match crate::process_identity::ProcessIdentity::read(old.pid) {
        Ok(current) => current.started == old.started,
        Err(_) => {
            let alive = unsafe { libc::kill(old.pid as i32, 0) };
            alive == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
        }
    }
}
pub fn presence_frame<'a>(
    run: &Run,
    panes: &'a [crate::herdr::Pane],
) -> Cow<'a, [crate::herdr::Pane]> {
    let mut result = Cow::Borrowed(panes);
    if !witness_matches(run) {
        return result;
    }
    let Some(process) = run
        .native_session
        .as_ref()
        .and_then(|w| w.identity.process.as_ref())
    else {
        return result;
    };
    if process.ensure_current().is_err() {
        return result;
    }
    if !panes.iter().any(|pane| {
        pane.agent.is_none()
            && Some(&pane.pane_id) == run.pane_id.as_ref()
            && pane.terminal_id == run.terminal_id
            && pane.agent_session == run.agent_session
    }) {
        return result;
    }
    for pane in result.to_mut() {
        if pane.agent.is_none()
            && Some(&pane.pane_id) == run.pane_id.as_ref()
            && pane.terminal_id == run.terminal_id
            && pane.agent_session == run.agent_session
        {
            pane.agent = Some(run.cli.clone());
            pane.agent_status = Some("unknown".into());
        }
    }
    result
}
pub(crate) fn observe(
    run: &Run,
    panes: &[crate::herdr::Pane],
    session: &str,
) -> crate::run_controls::Observation {
    let frame = presence_frame(run, panes);
    let observation = crate::run_controls::Observation::of(run, &frame, session);
    if process_may_be_alive(run) && !observation.verified {
        crate::run_controls::Observation::default()
    } else {
        observation
    }
}
pub fn candidate_frame(
    run: &Run,
    hello: &crate::run_controls::ClientHello,
    panes: &mut [crate::herdr::Pane],
) -> Result<()> {
    let Some(attempt) = run
        .continuations
        .last()
        .filter(|a| a.preview.action == Action::Resume)
    else {
        return Ok(());
    };
    let old = attempt
        .preview
        .native_session
        .as_ref()
        .and_then(|w| w.identity.process.as_ref())
        .context("No original native image")?;
    ensure!(
        hello.native.image.same_file(&old.image),
        "Resumed executable image differs from the confirmed native binary"
    );
    let pane = panes
        .iter_mut()
        .find(|p| Some(&p.pane_id) == run.pane_id.as_ref() && p.terminal_id == run.terminal_id)
        .context("Resumed terminal is unavailable")?;
    ensure!(
        pane.agent_session.is_some() && pane.agent_session == run.agent_session,
        "Original native UUID not observed"
    );
    ensure!(
        pane.agent.is_none() || pane.agent.as_deref() == Some(run.cli.as_str()),
        "A different CLI occupies the resumed terminal"
    );
    if pane.agent.is_none() {
        pane.agent = Some(run.cli.clone());
        pane.agent_status = Some("unknown".into());
    }
    Ok(())
}
fn validate_request(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 100
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)),
        "Invalid continuation request ID"
    );
    Ok(())
}
impl Run {
    /// The latest Resume that took or still may: a confirmed one, or the last
    /// attempt while its outcome is open. A refused or rolled-back Resume
    /// leaves the run as it was, so it does not count.
    pub(crate) fn held_resume(&self) -> Option<&Attempt> {
        let open = matches!(self.status, RunStatus::Launching | RunStatus::Unknown);
        self.continuations
            .iter()
            .rev()
            .enumerate()
            .find(|(age, attempt)| {
                attempt.preview.action == Action::Resume
                    && (attempt.confirmed_ms.is_some()
                        || (open && *age == 0 && attempt.observed_closed_ms.is_none()))
            })
            .map(|(_, attempt)| attempt)
    }
    /// Production caller has verified the new native binding before committing this boundary.
    pub(crate) fn confirm_resumed(&mut self, at: u64) {
        self.begin_process(at);
        // It holds its own conversation again. The successor keeps `replaces`.
        self.replaced_by = None;
        self.reported_status = None;
        self.reported_ms = None;
        self.status_parts = None;
        self.continuations
            .last_mut()
            .expect("verified Resume attempt")
            .confirmed_ms = Some(at);
    }
}

impl Store {
    pub fn continuation_request(&self, id: &str) -> Option<&Attempt> {
        self.data
            .runs
            .iter()
            .flat_map(|r| &r.continuations)
            .find(|a| a.request_id == id)
    }
    pub fn accepted_continuation(&self, request: &str, expected: &Preview) -> Result<Option<Run>> {
        validate_request(request)?;
        if let Some(receipt) = self.data.continuation_receipts.get(request) {
            ensure!(
                receipt.confirmation_hash == confirmation_hash(expected)?,
                "Continuation ID belongs to a different confirmation"
            );
            return self
                .data
                .runs
                .iter()
                .find(|r| r.id == receipt.result_run_id)
                .cloned()
                .map(Some)
                .context("Accepted continuation was deleted; this request cannot be repeated");
        }
        Ok(None)
    }
    pub fn begin_continuation(&mut self, request: &str, expected: &Preview) -> Result<(Run, bool)> {
        validate_request(request)?;
        if let Some(run) = self.accepted_continuation(request, expected)? {
            return Ok((run, false));
        }
        if let Some(attempt) = self.continuation_request(request) {
            ensure!(
                attempt.preview == *expected,
                "Continuation request is bound to a different confirmation"
            );
            return Ok((
                self.data
                    .runs
                    .iter()
                    .find(|r| r.id == attempt.result_run_id)
                    .context("Accepted continuation record is unavailable")?
                    .clone(),
                false,
            ));
        }
        let index = self
            .data
            .runs
            .iter()
            .position(|r| r.id == expected.run_id)
            .context("Unknown predecessor run")?;
        let previous = self.data.runs[index].clone();
        ensure!(
            preview(&self.data, &previous, expected.action)? == *expected,
            "Continuation changed; preview again"
        );
        self.record_continuation(request, expected)
    }
    fn record_continuation(&mut self, request: &str, expected: &Preview) -> Result<(Run, bool)> {
        let index = self
            .data
            .runs
            .iter()
            .position(|r| r.id == expected.run_id)
            .context("Unknown predecessor run")?;
        let previous = self.data.runs[index].clone();
        let hash = confirmation_hash(expected)?;
        let saved = self.data.clone();
        let result = if expected.action == Action::LaunchAgain {
            let mut next = self.build_run(
                &previous.workstream_id,
                &previous.cli,
                &previous.cwd,
                &previous.herdr_session,
                Some(expected.settings.clone()),
            )?;
            next.predecessor_run_id = Some(previous.id.clone());
            next.herdr_target = previous.herdr_target.clone();
            next.spoke_id = previous.spoke_id.clone();
            next.kind_number = self.allocate_kind_number(&next.workstream_id, next.agent_kind)?;
            self.data.runs.push(next.clone());
            next
        } else {
            let run = &mut self.data.runs[index];
            run.status = RunStatus::Launching;
            run.detail = "Resuming the same native conversation".into();
            run.pane_id = None;
            run.terminal_id = None;
            run.exited_ms = None;
            run.awaiting_owner = None;
            run.trust_decision = None;
            run.completed_ms = None;
            run.completion_outcome = None;
            run.completion_identity = None;
            run.reported_status = None;
            run.reported_ms = None;
            run.status_parts = None;
            run.clone()
        };
        let attempt = Attempt {
            request_id: request.into(),
            preview: expected.clone(),
            result_run_id: result.id.clone(),
            at_ms: crate::state::now_ms(),
            previous_pane: previous.pane_id,
            previous_terminal: previous.terminal_id,
            previous_completed_ms: previous.completed_ms,
            previous_completion_outcome: previous.completion_outcome,
            previous_completion_identity: previous.completion_identity,
            confirmed_ms: None,
            previous_reported_status: previous.reported_status,
            previous_reported_ms: previous.reported_ms,
            previous_status_parts: previous.status_parts,
            observed_closed_ms: None,
        };
        self.data.runs[index].continuations.push(attempt);
        self.data.continuation_receipts.insert(
            request.into(),
            Receipt {
                confirmation_hash: hash,
                result_run_id: result.id.clone(),
            },
        );
        if let Err(e) = self.save() {
            self.data = saved;
            return Err(e);
        }
        Ok((
            self.data
                .runs
                .iter()
                .find(|r| r.id == result.id)
                .unwrap()
                .clone(),
            true,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(path: &Path) -> (Store, Run) {
        let mut s = Store::open(path).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let settings = EffectiveLaunch {
            agent_kind: crate::state::AgentKind::Review,
            workstream_id: w.id.clone(),
            workflow_id: "old-template".into(),
            workflow_revision: 7,
            workflow_name: "Historical workflow".into(),
            host: "local".into(),
            cwd: "/tmp".into(),
            cli: "claude".into(),
            model: Some("sonnet".into()),
            instructions: "Private original instructions".into(),
            prompt: "Original task".into(),
            final_prompt: "Private original instructions\n\nOriginal task".into(),
        };
        let run = s
            .create_run_with_launch(&w.id, "claude", "/tmp", "demo", Some(settings))
            .unwrap();
        let run = s
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.exited_ms = Some(10);
                r.completed_ms = Some(9);
                r.pane_id = Some("old-pane".into());
                r.terminal_id = Some("old-terminal".into());
                r.agent_session = Some("01234567-89ab-cdef-0123-456789abcdef".into());
                r.source_request_id = Some("untouched-source-claim".into());
            })
            .unwrap();
        (s, run)
    }
    fn make_commander(store: &mut Store, id: &str) {
        let settings = store.data.runs[0].launch.clone().unwrap();
        store
            .update_run(id, |r| {
                let source = crate::planning::MapSource {
                    host: "local".into(),
                    checkout: "/tmp".into(),
                    path: "map.md".into(),
                    spoke_id: None,
                    herdr_session: "demo".into(),
                };
                r.source_preview = Some(crate::planning::SourcePreview {
                    request: crate::planning::SourceRequest::Commander {
                        map_id: "map".into(),
                    },
                    options: Default::default(),
                    source: crate::planning::RunSource::Commander {
                        map_id: "map".into(),
                        revision: "r".into(),
                        source,
                    },
                    settings,
                    execution_spoke_id: None,
                    execution_session: Some("demo".into()),
                });
            })
            .unwrap();
    }
    #[test]
    fn a_build_commander_is_not_launched_again() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, run) = fixture(&dir.path().join("state.json"));
        let mut expected = preview(&store.data, &run, Action::LaunchAgain).unwrap();
        make_commander(&mut store, &run.id);
        let refused = preview(&store.data, &store.data.runs[0], Action::LaunchAgain)
            .unwrap_err()
            .to_string();
        assert!(refused.contains("map page"), "{refused}");
        expected.run_id = run.id.clone();
        assert!(store.begin_continuation("again", &expected).is_err());
        assert_eq!(store.data.runs.len(), 1);
    }
    #[test]
    fn a_commander_is_not_resumed_beside_a_live_one() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, old) = fixture(&dir.path().join("state.json"));
        let mut expected = preview(&store.data, &old, Action::LaunchAgain).unwrap();
        expected.action = Action::Resume;
        make_commander(&mut store, &old.id);
        let live = store
            .create_run(&old.workstream_id, "claude", "/tmp", "demo")
            .unwrap();
        make_commander(&mut store, &live.id);
        for refused in [
            preview(&store.data, &store.data.runs[0], Action::Resume).unwrap_err(),
            store.begin_continuation("resume", &expected).unwrap_err(),
        ] {
            assert!(refused.to_string().contains(&live.id), "{refused:#}");
        }
        store
            .update_run(&live.id, |r| r.exited_ms = Some(20))
            .unwrap();
        let alone = preview(&store.data, &store.data.runs[0], Action::Resume).unwrap_err();
        assert!(!alone.to_string().contains("build commander"), "{alone:#}");
    }
    #[test]
    fn a_resumed_run_stays_resumed_after_its_replacement_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, run, successor) = replaced_fixture(&dir.path().join("state.json"));
        store.data.runs.retain(|r| r.id != successor.id);
        assert!(store.data.superseded(&run));
        begin_resume(&mut store, &run, "after-deletion");
        // An attempt that may still fail or be rolled back keeps the link.
        assert_eq!(store.data.runs[0].replaced_by, Some(successor.id));
        let resumed = store
            .update_run(&run.id, |r| r.confirm_resumed(100))
            .unwrap();
        assert!(!store.data.superseded(&resumed));
    }
    /// A run replaced by a cleared conversation, then restored and exited.
    fn replaced_fixture(path: &Path) -> (Store, Run, Run) {
        let (mut store, run) = fixture(path);
        let run = store.update_run(&run.id, |r| r.exited_ms = None).unwrap();
        let pane: crate::herdr::Pane = serde_json::from_value(serde_json::json!({
            "pane_id": "old-pane", "terminal_id": "old-terminal", "focused": false,
            "agent": "claude", "agent_session": "second"
        }))
        .unwrap();
        let successor = store.replace_conversation(&run.id, &pane).unwrap().new;
        store.set_run_archived(&run.id, false, None).unwrap();
        let run = store
            .update_run(&run.id, |r| r.exited_ms = Some(10))
            .unwrap();
        (store, run, successor)
    }
    fn begin_resume(store: &mut Store, run: &Run, request: &str) -> Run {
        let mut expected = preview(&store.data, run, Action::LaunchAgain).unwrap();
        expected.action = Action::Resume; // Pure transition; production still requires native admission.
        store.record_continuation(request, &expected).unwrap().0
    }
    #[test]
    fn a_resume_that_did_not_take_leaves_the_run_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, run, successor) = replaced_fixture(&dir.path().join("state.json"));
        let pending = begin_resume(&mut store, &run, "refused");
        assert!(!store.data.superseded(&pending), "a pending Resume holds");
        // A refusal restores the stopped record; so does a rollback.
        let refused = store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.exited_ms = Some(10);
            })
            .unwrap();
        assert!(store.data.superseded(&refused));
        assert_eq!(
            store.data.replacement_chain(&run.id).last().unwrap().id,
            successor.id
        );
    }
    #[test]
    fn opening_drops_the_link_of_a_run_resumed_before_confirmation_dropped_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let (mut store, run, successor) = replaced_fixture(&path);
        begin_resume(&mut store, &run, "resumed");
        store
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.continuations.last_mut().unwrap().confirmed_ms = Some(successor.created_ms);
                r.continuations.last_mut().unwrap().at_ms = successor.created_ms;
            })
            .unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        let resumed = store.data.runs.iter().find(|r| r.id == run.id).unwrap();
        assert_eq!(resumed.replaced_by, None);
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn codex_resume_runs_the_recorded_executable_with_the_original_conversation() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let (mut s, run) = fixture(&dir.path().join("state.json"));
        let executable = dir.path().join("codex");
        std::fs::write(&executable, "").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let meta = std::fs::metadata(&executable).unwrap();
        let mut process = crate::process_identity::ProcessIdentity::current().unwrap();
        // Above the macOS PID range, so the original process is verifiably gone.
        process.pid = i32::MAX as u32;
        process.executable = executable.to_str().unwrap().into();
        process.image = crate::process_identity::ImageIdentity {
            device: meta.dev(),
            inode: meta.ino(),
            address: 0,
            modified: [meta.mtime(), meta.mtime_nsec()],
            changed: [meta.ctime(), meta.ctime_nsec()],
            size: meta.len(),
        };
        let run = s
            .update_run(&run.id, |r| {
                r.cli = "codex".into();
                r.launch.as_mut().unwrap().cli = "codex".into();
                r.launch.as_mut().unwrap().model = None;
                r.herdr_target = Some(crate::herdr::HerdrTarget::tui("fixture"));
                let identity = crate::run_controls::Identity::of(r, "codex-cli 0.180.0".into())
                    .with_process(Some(process.clone()));
                r.native_session = Some(NativeSession { identity });
            })
            .unwrap();
        let native = preview(&s.data, &run, Action::Resume)
            .unwrap()
            .native_session
            .unwrap();
        let session = run.agent_session.as_deref().unwrap();
        assert_eq!(
            resume_command(&native, session, &["-c".into(), "k=\"v\"".into()]).unwrap(),
            format!(
                "'{}' 'resume' '{session}' '-c' 'k=\"v\"'",
                process.executable
            )
        );
    }
    #[test]
    fn an_unknown_owner_prompt_blocks_continuation_preview_and_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let (mut s, old) = fixture(&path);
        let expected = preview(&s.data, &old, Action::LaunchAgain).unwrap();
        let now = crate::state::now_ms();
        s.data.deliveries.push(crate::state::Delivery {
            request_id: "unknown-1".into(),
            run_id: old.id.clone(),
            origin: crate::state::DeliveryOrigin::Owner,
            from_run: None,
            state: crate::state::DeliveryState::Unknown,
            content: "body".into(),
            content_hash: "h".into(),
            salt: String::new(),
            created_ms: now,
            updated_ms: now,
            detail: String::new(),
            dismissed_ms: None,
            turn_mark: None,
        });
        let error = preview(&s.data, &old, Action::LaunchAgain)
            .unwrap_err()
            .to_string();
        assert!(error.contains("uncertain input"), "{error}");
        assert!(s.begin_continuation("blocked", &expected).is_err());
        assert_eq!(s.data.runs.len(), 1, "no run was created");
        // Dismissing it releases the block; the delivery stays unknown.
        s.data.deliveries[0].dismissed_ms = Some(1);
        assert!(preview(&s.data, &old, Action::LaunchAgain).is_ok());
    }
    #[test]
    fn new_conversation_freezes_history_and_retries_after_restart_without_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let (mut s, old) = fixture(&path);
        let expected = preview(&s.data, &old, Action::LaunchAgain).unwrap();
        s.data.launch_defaults.cli = "opencode".into();
        s.data.launch_defaults.model = None;
        let (next, created) = s.begin_continuation("confirmed-new", &expected).unwrap();
        assert!(created);
        assert_ne!(next.id, old.id);
        assert_eq!(next.predecessor_run_id, Some(old.id.clone()));
        assert_eq!(next.launch, old.launch);
        assert_eq!(next.kind_number, old.kind_number + 1);
        assert_eq!(next.source_request_id, None);
        assert_eq!(s.data.runs[0].source_request_id, old.source_request_id);
        assert_eq!(s.data.runs[0].completed_ms, old.completed_ms);
        assert!(preview(&s.data, &s.data.runs[0], Action::LaunchAgain)
            .unwrap_err()
            .to_string()
            .contains("previous continuation"));
        drop(s);
        let mut s = Store::open(&path).unwrap();
        let (same, created) = s.begin_continuation("confirmed-new", &expected).unwrap();
        assert!(!created);
        assert_eq!(same.id, next.id);
        assert_eq!(s.data.runs.len(), 2);
        let mut different = expected.clone();
        different.settings.prompt = "Other".into();
        assert!(s.begin_continuation("confirmed-new", &different).is_err());
        let ledger =
            std::fs::read_to_string(path.with_file_name("ledger.jsonl")).unwrap_or_default();
        assert!(!ledger.contains("Private original instructions"));
    }
    #[test]
    fn atomic_failed_confirmation_does_not_leave_a_run_or_allocate_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let (mut s, old) = fixture(&path);
        let expected = preview(&s.data, &old, Action::LaunchAgain).unwrap();
        let before = s.data.clone();
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(s.begin_continuation("failure", &expected).is_err());
        assert_eq!(s.data, before);
        std::fs::remove_dir(path.with_extension("json.tmp")).unwrap();
        assert!(s.begin_continuation("failure", &expected).unwrap().1);
        assert_eq!(s.data.runs.len(), 2);
    }
    #[test]
    fn unknown_active_archived_and_changed_settings_refuse_without_new_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let (mut s, run) = fixture(&dir.path().join("state.json"));
        let expected = preview(&s.data, &run, Action::LaunchAgain).unwrap();
        let edits: [fn(&mut Run); 5] = [
            |r: &mut Run| r.status = RunStatus::Unknown,
            |r: &mut Run| r.exited_ms = None,
            |r: &mut Run| {
                r.status = RunStatus::Failed;
                r.exited_ms = None;
                r.pane_id = None;
                r.terminal_id = None;
            },
            |r: &mut Run| r.archived_ms = Some(1),
            |r: &mut Run| r.launch = None,
        ];
        for edit in edits {
            let mut changed = run.clone();
            edit(&mut changed);
            assert!(preview(&s.data, &changed, Action::LaunchAgain).is_err());
        }
        s.update_run(&run.id, |r| {
            r.launch.as_mut().unwrap().workflow_revision = 8
        })
        .unwrap();
        assert!(s.begin_continuation("stale", &expected).is_err());
        assert_eq!(s.data.runs.len(), 1);
        let refusal = if cfg!(target_os = "macos") {
            "No process-verified native session; Resume is unavailable"
        } else {
            "Native resume is unverified for this CLI/host"
        };
        assert_eq!(
            preview(&s.data, &run, Action::Resume)
                .unwrap_err()
                .to_string(),
            refusal
        );
        for session in [
            "",
            "latest",
            "--continue",
            "../session",
            "01234567-89ab-cdef-0123-456789abcdef ",
        ] {
            assert!(!valid_session(session));
        }
        assert!(valid_session("01234567-89ab-cdef-0123-456789abcdef"));
    }
    /// Native resume trusts the CLI's major version: a newer minor passes the
    /// version cell (it may still stop at a later check), another major stops there.
    #[cfg(target_os = "macos")]
    #[test]
    fn native_resume_trusts_the_major_version_and_refuses_another() {
        let dir = tempfile::tempdir().unwrap();
        let (mut s, run) = fixture(&dir.path().join("state.json"));
        let session = "01234567-89ab-cdef-0123-456789abcdef";
        let refusal = "Native resume is unverified for this CLI/major version/host";
        for (version, refused) in [
            ("2.1.336 (Claude Code)", false),
            ("2.1.351 (Claude Code)", false),
            ("2.9.0 (Claude Code)", false),
            ("3.0.0 (Claude Code)", true),
            ("2.1.351", true),
        ] {
            let run = s
                .update_run(&run.id, |r| {
                    r.status = RunStatus::Running;
                    r.agent_session = Some(session.into());
                    let identity = crate::run_controls::Identity::of(r, version.into())
                        .with_process(Some(
                            crate::process_identity::ProcessIdentity::current().unwrap(),
                        ));
                    r.native_session = Some(NativeSession { identity });
                })
                .unwrap();
            let error = preview(&s.data, &run, Action::Resume)
                .map(|_| String::new())
                .unwrap_or_else(|e| e.to_string());
            assert_eq!(error == refusal, refused, "{version}: {error}");
        }
    }
    #[test]
    fn auto_close_resume_clears_attestation_preserves_rollback_and_rejects_old_phase_reports() {
        use crate::state::{CompletionIdentity, CompletionOutcome};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let (mut store, old) = fixture(&path);
        let old = store
            .update_run(&old.id, |r| {
                r.reported_ms = Some(9);
                r.completion_outcome = Some(CompletionOutcome::Succeeded);
                r.completion_identity = CompletionIdentity::of(r);
                r.auto_close.keep_open = true;
                r.auto_close.phase = crate::auto_close::Phase::KeptOpen;
            })
            .unwrap();
        assert!(old.successfully_completed());
        let mut expected = preview(&store.data, &old, Action::LaunchAgain).unwrap();
        expected.action = Action::Resume; // Pure transition; production still requires native admission.
        store
            .record_continuation("phase-boundary", &expected)
            .unwrap();
        let run = &store.data.runs[0];
        assert!(run.completion_outcome.is_none());
        assert!(run.completion_identity.is_none());
        let attempt = run.continuations.last().unwrap();
        assert_eq!(attempt.previous_completion_outcome, old.completion_outcome);
        assert_eq!(
            attempt.previous_completion_identity,
            old.completion_identity
        );
        assert!(attempt.confirmed_ms.is_none());
        store
            .update_run(&old.id, |r| {
                r.host = "linux".into();
                r.spoke_id = Some("spoke".into());
                r.pane_id = old.pane_id.clone();
                r.terminal_id = old.terminal_id.clone();
                r.status = RunStatus::Running;
                r.confirm_resumed(100); // Simulate only the already-verified success boundary.
            })
            .unwrap();
        let resumed = &store.data.runs[0];
        assert!(resumed.auto_close.keep_open);
        assert_eq!(resumed.auto_close.phase, crate::auto_close::Phase::KeptOpen);
        assert!(!resumed.successfully_completed());
        let mut report = crate::remote_mcp::RemoteEvent {
            sequence: 1,
            id: "delayed-old-success".into(),
            run_id: old.id.clone(),
            emitted_ms: 99,
            instance: Some(crate::remote_mcp::RemoteInstance {
                pane_id: old.pane_id.clone().unwrap(),
                terminal_id: old.terminal_id.clone().unwrap(),
                agent_session: old.agent_session.clone(),
            }),
            payload: crate::remote_mcp::RemotePayload::Status {
                parts: None,
                message: "Old completed phase".into(),
                completed: true,
                completion_outcome: Some(CompletionOutcome::Succeeded),
                ticket_gate: None,
            },
        };
        store
            .apply_remote_event("linux", "spoke", "demo", &report)
            .unwrap();
        assert!(
            store.data.runs[0].completed_ms.is_none(),
            "original event time cannot be stamped into the resumed phase"
        );
        report.id = "fresh-phase-success".into();
        report.emitted_ms = 101;
        store
            .apply_remote_event("linux", "spoke", "demo", &report)
            .unwrap();
        assert!(store.data.runs[0].successfully_completed());
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.data.runs[0].completion_phase_started_ms(), 100);
        assert!(store.data.runs[0].successfully_completed());
        assert!(store.data.runs[0].auto_close.keep_open);
    }

    #[test]
    fn auto_close_pre_upgrade_continuation_receipt_and_attempt_remain_compatible() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let (mut store, old) = fixture(&path);
        let expected = preview(&store.data, &old, Action::LaunchAgain).unwrap();
        let old_hash = confirmation_hash(&expected).unwrap();
        let (new, _) = store.record_continuation("pre-upgrade", &expected).unwrap();
        let legacy_attempt =
            serde_json::to_value(store.continuation_request("pre-upgrade").unwrap()).unwrap();
        for key in [
            "previous_completion_outcome",
            "previous_completion_identity",
            "confirmed_ms",
        ] {
            assert!(
                legacy_attempt.get(key).is_none(),
                "optional field must keep its old wire omission"
            );
        }
        let decoded: Attempt = serde_json::from_value(legacy_attempt.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), legacy_attempt);
        assert_eq!(
            store.data.continuation_receipts["pre-upgrade"].confirmation_hash,
            old_hash
        );
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store
                .accepted_continuation("pre-upgrade", &expected)
                .unwrap()
                .unwrap()
                .id,
            new.id
        );
        let mut rebound = expected;
        rebound.method.push_str(" changed");
        assert!(store
            .accepted_continuation("pre-upgrade", &rebound)
            .is_err());
    }

    #[test]
    fn resume_state_retains_run_history_questions_and_target_without_replaying_task() {
        let dir = tempfile::tempdir().unwrap();
        let (mut s, old) = fixture(&dir.path().join("state.json"));
        // Pure transition test. Production admission still requires measured native proof.
        let mut confirmed = preview(&s.data, &old, Action::LaunchAgain).unwrap();
        confirmed.action = Action::Resume;
        let (resumed, created) = s.record_continuation("same-session", &confirmed).unwrap();
        assert!(created);
        assert_eq!(resumed.id, old.id);
        assert_eq!(resumed.agent_session, old.agent_session);
        assert_eq!(resumed.herdr_target, old.herdr_target);
        assert_eq!(resumed.source_request_id, old.source_request_id);
        assert_eq!(resumed.launch, old.launch);
        assert_eq!(resumed.created_ms, old.created_ms);
        assert_eq!(resumed.kind_number, old.kind_number);
        assert!(resumed.completed_ms.is_none());
        assert!(resumed.exited_ms.is_none());
        assert!(resumed.pane_id.is_none());
        assert_eq!(s.data.runs.len(), 1);
        assert_eq!(
            s.data.runs[0].continuations[0].previous_completed_ms,
            old.completed_ms
        );
    }
}

#[cfg(test)]
mod receipt_and_host_tests {
    use super::*;
    #[test]
    fn retained_receipt_blocks_resurrection_and_payload_rebinding_after_record_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = Store::open(&path).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        let settings = EffectiveLaunch {
            agent_kind: Default::default(),
            workstream_id: w.id.clone(),
            workflow_id: String::new(),
            workflow_revision: 0,
            workflow_name: "Direct".into(),
            host: "local".into(),
            cwd: "/tmp".into(),
            cli: "claude".into(),
            model: None,
            instructions: String::new(),
            prompt: String::new(),
            final_prompt: String::new(),
        };
        let old = store
            .create_run_with_launch(&w.id, "claude", "/tmp", "demo", Some(settings))
            .unwrap();
        let old = store
            .update_run(&old.id, |r| {
                r.status = RunStatus::Failed;
                r.no_herdr_launch_attempt = true;
            })
            .unwrap();
        let expected = preview(&store.data, &old, Action::LaunchAgain).unwrap();
        let (new, _) = store
            .begin_continuation("durable-receipt", &expected)
            .unwrap();
        store.data.runs.clear();
        store.save().unwrap();
        drop(store);
        let mut store = Store::open(&path).unwrap();
        assert!(store
            .begin_continuation("durable-receipt", &expected)
            .is_err());
        assert!(store.data.runs.is_empty());
        let receipt = &store.data.continuation_receipts["durable-receipt"];
        assert_eq!(receipt.result_run_id, new.id);
        assert_eq!(receipt.confirmation_hash.len(), 64);
        let mut altered = expected.clone();
        altered.run_id = "different-parent".into();
        assert!(store
            .accepted_continuation("durable-receipt", &altered)
            .is_err());
    }
    #[test]
    fn remote_native_resume_is_explicitly_unsupported_and_new_launch_keeps_host_identity() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        let remote = s
            .update_run(&r.id, |r| {
                r.host = "linux".into();
                r.spoke_id = Some("old-spoke".into());
                r.status = RunStatus::Running;
                r.exited_ms = Some(1);
                r.launch = Some(EffectiveLaunch {
                    agent_kind: Default::default(),
                    workstream_id: w.id.clone(),
                    workflow_id: String::new(),
                    workflow_revision: 0,
                    workflow_name: "Remote historical".into(),
                    host: "linux".into(),
                    cwd: "/tmp".into(),
                    cli: "claude".into(),
                    model: None,
                    instructions: String::new(),
                    prompt: String::new(),
                    final_prompt: String::new(),
                });
            })
            .unwrap();
        let next = preview(&s.data, &remote, Action::LaunchAgain).unwrap();
        assert_eq!(next.settings.host, "linux");
        assert_eq!(next.spoke_id, remote.spoke_id);
        assert_eq!(next.target, remote.herdr_target.clone().unwrap());
        assert!(preview(&s.data, &remote, Action::Resume)
            .unwrap_err()
            .to_string()
            .contains("unverified for this CLI/host"));
    }
}

#[cfg(test)]
mod presence_tests {
    use super::*;
    use crate::herdr::Pane;
    fn resumed() -> Run {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let run = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        let mut run = s
            .update_run(&run.id, |r| {
                r.status = RunStatus::Running;
                r.pane_id = Some("p".into());
                r.terminal_id = Some("t".into());
                r.agent_session = Some("01234567-89ab-cdef-0123-456789abcdef".into());
                r.native_approval_pending = true;
            })
            .unwrap();
        let settings = EffectiveLaunch {
            agent_kind: Default::default(),
            workstream_id: w.id,
            workflow_id: String::new(),
            workflow_revision: 0,
            workflow_name: String::new(),
            host: "local".into(),
            cwd: "/tmp".into(),
            cli: "claude".into(),
            model: None,
            instructions: String::new(),
            prompt: String::new(),
            final_prompt: String::new(),
        };
        let identity = crate::run_controls::Identity::of(&run, "2.1.336 (Claude Code)".into())
            .with_process(Some(
                crate::process_identity::ProcessIdentity::current().unwrap(),
            ));
        run.native_session = Some(NativeSession {
            identity: identity.clone(),
        });
        run.continuations.push(Attempt {
            request_id: "resume".into(),
            preview: Preview {
                action: Action::Resume,
                run_id: run.id.clone(),
                settings,
                target: run.herdr_target.clone().unwrap(),
                spoke_id: None,
                exited_ms: Some(1),
                native_session: Some(NativeSession { identity }),
                method: String::new(),
            },
            result_run_id: run.id.clone(),
            at_ms: 1,
            previous_pane: Some("old".into()),
            previous_terminal: Some("old".into()),
            previous_completed_ms: None,
            previous_completion_outcome: None,
            previous_completion_identity: None,
            confirmed_ms: None,
            previous_reported_status: None,
            previous_reported_ms: None,
            previous_status_parts: None,
            observed_closed_ms: None,
        });
        run
    }
    fn frame(run: &Run) -> Pane {
        serde_json::from_value(serde_json::json!({"pane_id":"p","terminal_id":"t","focused":false,"agent_session":run.agent_session,"agent_status":"idle"})).unwrap()
    }
    #[test]
    fn restoring_the_report_of_a_resume_that_did_not_take_records_nothing() {
        let mut run = resumed();
        run.continuations[0].previous_reported_ms = Some(7);
        let reports = |reported_ms: u64| {
            let mut old = crate::state::StateData::default();
            old.runs.push(run.clone());
            let mut new = old.clone();
            new.runs[0].reported_status = Some("blocked".into());
            new.runs[0].reported_ms = Some(reported_ms);
            crate::ledger::changes(&old, &new)
                .into_iter()
                .filter(|e| e.kind == "status_reported")
                .count()
        };
        assert_eq!(reports(7), 0);
        assert_eq!(reports(8), 1);
    }
    #[test]
    fn active_process_presence_never_invents_idle_or_clears_native_requests() {
        let mut run = resumed();
        let pane = frame(&run);
        let result = presence_frame(&run, std::slice::from_ref(&pane));
        assert_eq!(result[0].agent.as_deref(), Some("claude"));
        assert_eq!(result[0].agent_status.as_deref(), Some("unknown"));
        observe(&run, &[pane], "demo").reconcile(&mut run);
        assert!(run.exited_ms.is_none());
        assert!(run.pending_native_approval());
    }
    #[test]
    fn missing_reused_or_changed_process_evidence_cannot_falsely_mark_exit() {
        let run = resumed();
        let edits: [fn(&mut Pane); 2] = [
            |p: &mut Pane| p.agent_session = None,
            |p: &mut Pane| p.terminal_id = Some("reused".into()),
        ];
        for edit in edits {
            let mut current = run.clone();
            let mut pane = frame(&current);
            edit(&mut pane);
            observe(&current, &[pane], "demo").reconcile(&mut current);
            assert!(current.exited_ms.is_none());
            assert!(current.pending_native_approval());
        }
        let mut changed = run.clone();
        changed
            .native_session
            .as_mut()
            .unwrap()
            .identity
            .process
            .as_mut()
            .unwrap()
            .image
            .inode += 1;
        let pane = frame(&changed);
        assert!(process_may_be_alive(&changed));
        observe(&changed, &[pane], "demo").reconcile(&mut changed);
        assert!(changed.exited_ms.is_none());
    }
    #[test]
    fn candidate_binding_requires_exact_native_image_terminal_and_fresh_uuid() {
        let run = resumed();
        let native = run
            .native_session
            .as_ref()
            .unwrap()
            .identity
            .process
            .clone()
            .unwrap();
        let hello = crate::run_controls::ClientHello {
            run_id: run.id.clone(),
            client: crate::run_controls::ClientInfo {
                name: "claude-code".into(),
                version: "2.1.336".into(),
            },
            bridge: native.clone(),
            native,
            pane_id: "p".into(),
        };
        let mut pane = vec![frame(&run)];
        candidate_frame(&run, &hello, &mut pane).unwrap();
        assert_eq!(pane[0].agent_status.as_deref(), Some("unknown"));
        let mut pane = vec![frame(&run)];
        pane[0].agent_session = Some("other".into());
        assert!(candidate_frame(&run, &hello, &mut pane).is_err());
        let mut changed = hello.clone();
        changed.native.image.inode += 1;
        assert!(candidate_frame(&run, &changed, &mut [frame(&run)]).is_err());
        let mut pane = vec![frame(&run)];
        pane[0].terminal_id = Some("new".into());
        assert!(candidate_frame(&run, &hello, &mut pane).is_err());
    }
}
