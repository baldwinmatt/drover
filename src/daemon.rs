//! Hub daemon: owns `state.json` and the Herdr observer, and serves a
//! line-delimited JSON protocol on a Unix socket (mode 0600).

use crate::herdr::NewTab;
use crate::herdr::{
    input_box_hold, input_line_check, input_would_stall, is_repository_trust_dialog,
    is_trust_dialog, reconnecting_check, trust_keys, HerdrClient, HerdrError, HerdrTarget, Pane,
};
use crate::host::{Herdr, HostState, Link};
use crate::spoke::{tab_from, Outcome};
use crate::state::DeliveryState;
use crate::state::FIRST_PROMPT_TIMEOUT;
use crate::state::LOCAL_HOST;
use crate::state::PROMPT_UNSENT;
use crate::state::{InputOutcome, QuestionStatus, Run, RunStatus, Store};
use crate::verify::{matching_instance, unchecked, verify, Verification};
use anyhow::{Context, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

mod protocol;
pub use protocol::{
    HostView, McpSetup, Request, Response, RunView, StaleKind, StaleNotice, UnknownWorkstream,
};

mod archive;
use archive::TerminalAbsence;

mod artifacts;

mod authentication;
use authentication::{
    AuthenticationAdmissionGuard, AuthenticationAdmissions, AuthenticationConfirmation,
    ADMISSION_TOKEN,
};

mod auto_close;

mod continuation;
use continuation::{
    continuation_label, record_line_limit_refusal, recorded_continuation_label, resume_request,
};
mod controls;

mod dispatch;

mod github_watch;

mod hosts;
use hosts::{affected_by_outage, tracks_local_pane, HOST_POLL};

mod labels;
pub(crate) use labels::invisible;
use labels::{cli_label, launch_tab_label, recorded_launch_tab_label};

mod launch;
use launch::LaunchSelection;

mod maps;
mod messages;
use maps::{run_map_archived, MapObservationLocks, SourceSweep};

mod prompts;

mod questions;

mod runs;
use runs::{claim_attention, TabRenameRetries};

mod settings;

mod sources;

mod standing;
#[cfg(test)]
use sources::ReleaseOutcome;

mod trust;
use trust::{local_trust_keys, trust_id};

mod waits;
mod work;
pub use work::WorkReport;

mod runtime;
use runtime::configured_link;
#[cfg(test)]
use runtime::monitor;
pub use runtime::run_configured;

mod socket;
#[cfg(test)]
use socket::serve_conn;
pub use socket::{bind, bind_spoke, call, lock_state_directory, BoundSocket};

type PaneSnapshot = Result<Vec<Pane>, HerdrError>;

struct Hub {
    authentication: crate::cli_auth::Cache,
    authentication_admissions: Mutex<AuthenticationAdmissions>,
    authentication_confirmations: Mutex<HashMap<String, AuthenticationConfirmation>>,
    store: Arc<Mutex<Store>>,
    client_versions: Mutex<crate::run_controls::VersionRegistry>,
    /// Runtime-only minimum grace: wall-clock corrections cannot cause early input.
    auto_close_graces: Mutex<HashMap<String, (u64, tokio::time::Instant)>>,
    herdr: HerdrClient,
    remotes: Mutex<BTreeMap<String, Arc<Link>>>,
    settings: Mutex<crate::settings::Settings>,
    mcp: McpSetup,
    /// Woken whenever an owner saves an answer.
    answered: tokio::sync::Notify,
    interactions: tokio::sync::Mutex<()>,
    /// Serialises every Herdr workspace lookup, create and rebind.
    workspace_lock: tokio::sync::Mutex<()>,
    /// The local pane read that has not started yet, which new requests join.
    host_observations: Mutex<Weak<tokio::sync::OnceCell<PaneSnapshot>>>,
    /// Held while a local pane read runs, so the next one gathers its requests.
    host_reading: tokio::sync::Mutex<()>,
    host_snapshot: Mutex<Option<PaneSnapshot>>,
    github_observations: tokio::sync::Mutex<()>,
    github_session: Arc<Mutex<crate::github::Session>>,
    /// In-memory throttles: last add-time check per repository, last manual refresh.
    github_checked: Mutex<HashMap<String, std::time::Instant>>,
    github_pressed: Mutex<Option<std::time::Instant>>,
    reconcile_retries: Mutex<HashMap<String, (tokio::time::Instant, Duration)>>,
    absences: crate::run_controls::AbsenceTracker,
    /// Exited runs whose conversation has been seen back once.
    returns: crate::run_controls::AbsenceTracker,
    source_launches: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// One lock per run with a live-tab rename in flight (entries leave when idle).
    tab_renames: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    tab_rename_retries: TabRenameRetries,
    source_observations: MapObservationLocks,
    local_map_reads: Arc<Mutex<HashSet<String>>>,
    active_waits: Mutex<HashMap<String, usize>>,
    resuming_prompts: Mutex<HashSet<String>>,
    /// Runs whose task prompt the pane's screen is withholding right now.
    screen_holds: Mutex<HashMap<String, launch::ScreenHold>>,
    /// Questions whose failed wake claim has been logged in this process.
    wake_claim_failures_logged: Mutex<HashSet<String>>,
    history_reader: Arc<tokio::sync::Mutex<crate::history::Reader>>,
}

/// A session name no run records, for an endpoint that cannot be resolved.
const UNRESOLVED_SESSION: &str = "\u{0}unresolved-endpoint";

#[cfg(test)]
thread_local! {
    /// Test seam for `Hub::control_capability`; see there.
    static ENABLE_UNPROVEN_CONTROLS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod test_support;
