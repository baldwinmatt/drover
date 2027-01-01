//! `drover queue` and `drover runs`: the browser's Needs you and run list over the owner socket.
//!
//! The queue rules mirror `allNeeds`, `needs` and `queue` in `src/ui/script-state.js`;
//! `tests/fixtures/needs-you.json` holds both to the same order.
//!
//! Output is an allowlist: question and answer text, agent report text and provider error
//! text are never copied into it.

use crate::artifacts::ArtifactData;
use crate::daemon::invisible;
use crate::daemon::{self, HostView, Request, StaleNotice};
use crate::github::{HealthCode, RepositoryWatch};
use crate::herdr::HerdrError;
use crate::host::HostState;
use crate::planning::{PlanningData, TrackedMap};
use crate::run_list::{status_label, RunFilter, RunSummary};
use crate::state::{
    now_ms, open_blocker, run_display_name, uncertain_input_ids, ArchiveOverrides, HostOutage,
    Priority, Project, Question, QuestionStatus, RunStatus, Workstream, LOCAL_HOST,
};
use crate::verify::VerificationState;
use crate::work::{Evidence, EvidenceKind, Target, WorkItem};
use anyhow::{bail, ensure, Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use crate::run_list::LARGEST_PAGE;

const SCHEMA_VERSION: u8 = 1;

#[derive(Deserialize)]
struct Overview {
    #[serde(default)]
    ledger_error: Option<String>,
    projects: Vec<Project>,
    workstreams: Vec<Workstream>,
    #[serde(default)]
    queue_acks: BTreeMap<String, u64>,
    #[serde(default)]
    stale_runs: BTreeMap<String, StaleNotice>,
    #[serde(default)]
    unverified_archives: BTreeMap<String, ArchiveOverrides>,
}

#[derive(Deserialize)]
struct RunPage {
    runs: Vec<RunSummary>,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct Questions {
    questions: Vec<Question>,
}

#[derive(Deserialize)]
struct Panes {
    error: Option<HerdrError>,
    outage: Option<HostOutage>,
    #[serde(default)]
    affected_run_ids: Vec<String>,
}

#[derive(Deserialize)]
struct Hosts {
    hosts: Vec<HostView>,
}

#[derive(Deserialize)]
struct Artifacts {
    artifact_data: ArtifactData,
    /// Absent from a hub older than `drover work`.
    work: Option<Vec<WorkItem>>,
}

#[derive(Deserialize)]
struct Planning {
    planning: PlanningData,
}

/// Everything the browser builds Needs you from.
#[derive(Deserialize)]
struct QueueSources {
    overview: Overview,
    runs: Vec<RunSummary>,
    questions: Questions,
    panes: Panes,
    hosts: Hosts,
    artifacts: Artifacts,
    planning: Planning,
}

/// The `drover queue --json` document; its schema is in `docs/run-api.md`.
#[derive(Debug, Serialize)]
pub struct Queue {
    pub version: u8,
    pub items: Vec<Item>,
    pub warnings: Vec<String>,
}

/// One Needs you row.
#[derive(Debug, Serialize)]
pub struct Item {
    pub id: String,
    pub kind: &'static str,
    /// Absent for host warnings, which no priority hides.
    pub priority: Option<Priority>,
    pub since_ms: u64,
    pub project: Option<String>,
    pub workstream: Option<String>,
    pub run_id: Option<String>,
    pub run: Option<String>,
    pub question_id: Option<String>,
    pub host: Option<String>,
    pub subject: Option<String>,
    pub verification: Option<VerificationState>,
    /// The row rests on a last-known observation that could not be refreshed.
    pub stale: bool,
    /// An agent cannot go on until the owner acts.
    #[serde(skip)]
    blocking: bool,
}

/// The `drover runs --json` document; its schema is in `docs/run-api.md`.
#[derive(Debug, Serialize)]
pub struct Runs {
    pub version: u8,
    pub runs: Vec<RunRow>,
    pub warnings: Vec<String>,
}

/// One run, without any text the agent or owner wrote about it.
#[derive(Debug, Serialize)]
pub struct RunRow {
    pub id: String,
    pub name: String,
    pub cli: String,
    pub status: &'static str,
    pub host: String,
    pub project: Option<String>,
    pub workstream: Option<String>,
    pub created_ms: u64,
    pub verification: VerificationState,
    pub stale: bool,
    pub archived: bool,
    /// Warnings the owner overrode to archive the run; its process may still be running.
    pub archive_warnings: Vec<String>,
}

async fn read<T: DeserializeOwned>(socket: &Path, request: Request) -> Result<T> {
    let reply = daemon::call(socket, &request).await.map_err(|error| {
        let absent = error.chain().any(|cause| {
            cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                )
            })
        });
        if absent {
            error.context(format!(
                "No hub is running on {}. Start it, or pass --state-dir or --socket for the hub you mean",
                socket.display()
            ))
        } else {
            error
        }
    })?;
    ensure!(
        reply["ok"] == true,
        "{}",
        reply["error"]
            .as_str()
            .unwrap_or("the hub refused the read")
    );
    serde_json::from_value(reply).context("the hub replied in a shape this build does not read")
}

async fn read_page(
    socket: &Path,
    filter: &RunFilter,
    cursor: Option<String>,
    limit: Option<usize>,
) -> Result<RunPage> {
    let request = Request::RunSummariesV1 {
        filter: filter.clone(),
        cursor,
        limit,
    };
    read(socket, request).await
}

async fn read_all_runs(socket: &Path, filter: RunFilter) -> Result<Vec<RunSummary>> {
    let mut runs = Vec::new();
    let mut cursor = None;
    loop {
        let page = read_page(socket, &filter, cursor, Some(LARGEST_PAGE)).await?;
        runs.extend(page.runs);
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(runs);
        }
    }
}

/// The runs the browser loads: the newest page plus every run needing attention.
async fn read_queue_runs(socket: &Path) -> Result<Vec<RunSummary>> {
    let newest = read_page(socket, &RunFilter::default(), None, None).await?;
    let mut runs = newest.runs;
    // One page that holds every run already holds the attention ones.
    if newest.next_cursor.is_some() {
        let attention = RunFilter {
            attention: true,
            ..RunFilter::default()
        };
        runs.extend(read_all_runs(socket, attention).await?);
    }
    Ok(runs)
}

/// Needs you as the running hub at `socket` would show it. Fails when no hub answers.
pub async fn queue(socket: &Path) -> Result<Queue> {
    let (overview, runs, questions, panes, hosts, artifacts, planning) = tokio::try_join!(
        read(socket, Request::Overview),
        read_queue_runs(socket),
        read(socket, Request::Questions),
        read(socket, Request::Panes),
        read(socket, Request::Hosts),
        read(socket, Request::Artifacts),
        read(socket, Request::Planning),
    )?;
    Ok(build_queue(QueueSources {
        overview,
        runs,
        questions,
        panes,
        hosts,
        artifacts,
        planning,
    }))
}

/// Every retained run, newest first. Archived runs only with `include_archived`.
pub async fn runs(socket: &Path, include_archived: bool) -> Result<Runs> {
    let (overview, summaries, panes) = tokio::try_join!(
        read::<Overview>(socket, Request::Overview),
        read_all_runs(socket, RunFilter::default()),
        read::<Panes>(socket, Request::Panes),
    )?;
    let names = Names::new(&overview);
    let runs = summaries
        .into_iter()
        .map(|run| RunRow {
            name: display_name(&run),
            status: status_label(run.status, run.exited_ms, run.awaiting_owner.is_some()),
            project: names.project_of(Some(&run.workstream_id), None),
            workstream: names.workstream(&run.workstream_id),
            verification: run.verification.state,
            stale: overview.stale_runs.contains_key(&run.id),
            archived: run.archived_ms.is_some() || names.archived(Some(&run.workstream_id), None),
            archive_warnings: overview
                .unverified_archives
                .get(&run.id)
                .map(ArchiveOverrides::all_codes)
                .unwrap_or_default(),
            created_ms: run.created_ms,
            id: run.id,
            cli: run.cli,
            host: run.host,
        })
        .filter(|row| include_archived || !row.archived)
        .collect();
    Ok(Runs {
        version: SCHEMA_VERSION,
        runs,
        warnings: warnings(overview.ledger_error, &panes),
    })
}

/// The `drover work --json` document; its schema is in `docs/run-api.md`.
#[derive(Debug, Serialize)]
pub struct Work {
    pub version: u8,
    pub items: Vec<WorkRow>,
    pub warnings: Vec<String>,
}

/// Targets standing for the same work, and the live runs on them.
#[derive(Debug, Serialize)]
pub struct WorkRow {
    pub targets: Vec<Target>,
    pub runs: Vec<WorkRowRun>,
}

/// One run in a [`WorkRow`].
#[derive(Debug, Serialize)]
pub struct WorkRowRun {
    pub id: String,
    pub name: String,
    pub project: Option<String>,
    pub workstream: Option<String>,
    pub host: String,
    pub status: &'static str,
    pub evidence: Vec<Evidence>,
}

/// Every branch and pull request a live run has reported or claimed.
pub async fn work(socket: &Path) -> Result<Work> {
    let (overview, summaries, panes, artifacts) = tokio::try_join!(
        read::<Overview>(socket, Request::Overview),
        read_all_runs(socket, RunFilter::default()),
        read::<Panes>(socket, Request::Panes),
        read::<Artifacts>(socket, Request::Artifacts),
    )?;
    let names = Names::new(&overview);
    let runs: BTreeMap<&str, &RunSummary> = summaries.iter().map(|r| (r.id.as_str(), r)).collect();
    let items = artifacts
        .work
        .context("the running hub is older than `drover work`; restart it on this build")?
        .into_iter()
        .map(|item| WorkRow {
            targets: item.targets.into_iter().collect(),
            runs: item
                .runs
                .into_iter()
                .filter_map(|work| {
                    let run = runs.get(work.run_id.as_str())?;
                    Some(WorkRowRun {
                        id: work.run_id,
                        name: display_name(run),
                        project: names.project_of(Some(&run.workstream_id), None),
                        workstream: names.workstream(&run.workstream_id),
                        host: run.host.clone(),
                        status: status_label(
                            run.status,
                            run.exited_ms,
                            run.awaiting_owner.is_some(),
                        ),
                        evidence: work.evidence,
                    })
                })
                .collect(),
        })
        .collect();
    Ok(Work {
        version: SCHEMA_VERSION,
        items,
        warnings: warnings(overview.ledger_error, &panes),
    })
}

fn warnings(ledger_error: Option<String>, panes: &Panes) -> Vec<String> {
    let mut warnings: Vec<String> = ledger_error.into_iter().collect();
    if panes.error.is_some() {
        warnings.push("Local Herdr is unreachable, so local runs are not verified".into());
    }
    warnings
}

struct Names<'a> {
    projects: BTreeMap<&'a str, &'a Project>,
    workstreams: BTreeMap<&'a str, &'a Workstream>,
}

impl<'a> Names<'a> {
    fn new(overview: &'a Overview) -> Self {
        Self {
            projects: overview
                .projects
                .iter()
                .map(|p| (p.id.as_str(), p))
                .collect(),
            workstreams: overview
                .workstreams
                .iter()
                .map(|w| (w.id.as_str(), w))
                .collect(),
        }
    }

    fn project(&self, workstream: Option<&str>, project: Option<&str>) -> Option<&'a Project> {
        let id = project.or_else(|| {
            self.workstreams
                .get(workstream?)
                .map(|w| w.project_id.as_str())
        })?;
        self.projects.get(id).copied()
    }

    fn project_of(&self, workstream: Option<&str>, project: Option<&str>) -> Option<String> {
        self.project(workstream, project).map(|p| p.name.clone())
    }

    fn workstream(&self, id: &str) -> Option<String> {
        self.workstreams.get(id).map(|w| w.name.clone())
    }

    fn archived(&self, workstream: Option<&str>, project: Option<&str>) -> bool {
        workstream
            .and_then(|id| self.workstreams.get(id))
            .is_some_and(|w| w.archive.is_some())
            || self
                .project(workstream, project)
                .is_some_and(|p| p.archive.is_some())
    }

    fn priority(&self, workstream: Option<&str>, project: Option<&str>) -> Priority {
        match workstream {
            Some(id) => self.workstreams.get(id).map(|w| w.priority),
            None => self.project(None, project).map(|p| p.priority),
        }
        .unwrap_or(Priority::Next)
    }
}

fn display_name(run: &RunSummary) -> String {
    run_display_name(run.custom_name.as_deref(), run.agent_kind, run.kind_number)
}

/// A row before the scope, priority and acknowledgement rules apply.
struct Candidate<'a> {
    item: Item,
    run: Option<&'a RunSummary>,
    workstream_id: Option<&'a str>,
    project_id: Option<&'a str>,
    ack_version: u64,
}

impl<'a> Candidate<'a> {
    fn new(id: String, kind: &'static str, since_ms: u64) -> Self {
        Self {
            item: Item {
                id,
                kind,
                priority: None,
                since_ms,
                project: None,
                workstream: None,
                run_id: None,
                run: None,
                question_id: None,
                host: None,
                subject: None,
                verification: None,
                stale: false,
                blocking: false,
            },
            run: None,
            workstream_id: None,
            project_id: None,
            ack_version: since_ms,
        }
    }

    fn for_run(id: String, kind: &'static str, since_ms: u64, run: &'a RunSummary) -> Self {
        let mut candidate = Self::new(id, kind, since_ms);
        candidate.run = Some(run);
        candidate
    }
}

fn map_candidate(map: &TrackedMap) -> Option<Candidate<'_>> {
    if map.archive.is_some() {
        return None;
    }
    let actionable = map.snapshot.as_ref().map_or(0, |snapshot| {
        snapshot
            .tickets
            .iter()
            .filter(|t| t.frontier() || t.decision_pending())
            .count()
    });
    if map.unavailable.is_none() && actionable == 0 {
        return None;
    }
    let problem_since = map.attention_since_ms.or(map.source_problem_since_ms);
    let since = problem_since
        .or(map.snapshot.as_ref().map(|s| s.read_ms))
        .unwrap_or(map.last_checked_ms);
    let title = map.snapshot.as_ref().map_or(&map.source.path, |s| &s.title);
    let mut candidate = Candidate::new(format!("map:{}", map.id), "map", since);
    candidate.project_id = Some(&map.project_id);
    candidate.ack_version = problem_since.unwrap_or(0);
    candidate.item.host = Some(map.source.host.clone());
    candidate.item.stale = map.unavailable.is_some();
    candidate.item.subject = Some(if map.unavailable.is_some() {
        format!("{title} · source unavailable, frontier unverified")
    } else {
        format!("{title} · {actionable} frontier")
    });
    Some(candidate)
}

/// The item for a blocker an unfinished run reported, unless a question asked
/// since then already puts the run in the queue.
fn blocked_candidate<'a>(run: &'a RunSummary, questions: &[Question]) -> Option<Candidate<'a>> {
    let parts = run.status_parts.as_deref()?;
    open_blocker(
        Some(parts),
        run.completed_ms,
        run.completion_outcome,
        run.exited_ms,
    )?;
    let since = parts.blocked_since_ms?;
    let asked = questions
        .iter()
        .any(|q| q.run_id == run.id && q.status == QuestionStatus::Waiting && q.asked_ms >= since);
    if asked {
        return None;
    }
    let mut candidate = Candidate::for_run(format!("blocked:{}", run.id), "blocked", since, run);
    candidate.item.blocking = true;
    Some(candidate)
}

fn run_candidates(run: &RunSummary) -> Vec<Candidate<'_>> {
    let mut found = Vec::new();
    if run.control_unsettled
        || run.exit_claim_attention
        || run.exited_approval_pending
        || (run.native_request_pending && !run.native_blocked)
    {
        let since = run
            .last_control
            .as_ref()
            .map(|c| c.at_ms)
            .or(run.exited_ms)
            .unwrap_or(run.created_ms);
        let mut candidate =
            Candidate::for_run(format!("control:{}", run.id), "control", since, run);
        candidate.item.blocking =
            run.native_request_pending && !run.native_blocked && !run.exited_approval_pending;
        found.push(candidate);
    }
    let uncertain = !run.owner_prompt_unknown.is_empty()
        || !uncertain_input_ids(run.launch_prompt_outcome, run.trust_decision.as_ref())
            .is_subset(&run.delivery_acknowledgements);
    if let Some(completed) = run.completed_ms {
        if run.completion_outcome == Some(crate::state::CompletionOutcome::Succeeded)
            && !run.closed_by_exit
            && !run.completion_problem
            && run.archived_ms.is_none()
            && run.waits.is_empty()
            && !uncertain
        {
            found.push(Candidate::for_run(
                format!("fin:{}", run.id),
                "finished",
                completed,
                run,
            ));
        }
    }
    let verified = run.verification.state == VerificationState::Verified;
    let launch_wait =
        run.awaiting_owner.is_some() && run.status == RunStatus::Launching && verified;
    let at_prompt = launch_wait || (run.native_blocked && verified);
    if uncertain || run.completion_problem || at_prompt {
        let kind = if uncertain {
            "uncertain"
        } else if run.awaiting_owner.as_deref() == Some("trust_folder") {
            "trust"
        } else if run.completion_problem {
            "reported"
        } else {
            "native"
        };
        let since = run
            .attention_since_ms
            .or(run.reported_ms)
            .unwrap_or(run.created_ms);
        let mut candidate = Candidate::for_run(format!("t:{}", run.id), kind, since, run);
        candidate.item.blocking = at_prompt;
        found.push(candidate);
    }
    found
}

fn host_line(host: &HostView) -> String {
    let affected = format!(
        "{} run{} affected",
        host.affected_runs,
        if host.affected_runs == 1 { "" } else { "s" }
    );
    if host.state == HostState::IdentityMismatch {
        format!("Host {} answers as a different spoke · {affected}", host.id)
    } else {
        format!("Host {} unreachable · {affected}", host.id)
    }
}

/// One candidate for the watches that fail with one code on one credential, as
/// `watchNeeds` in `src/ui/script-state.js` groups them.
fn watch_needs<'a>(
    watches: &'a [RepositoryWatch],
    names: &Names<'_>,
    now: u64,
) -> Vec<Candidate<'a>> {
    let since = |w: &RepositoryWatch| w.failing_since_ms.or(w.health_since_ms).unwrap_or(0);
    let mut groups: BTreeMap<String, Vec<&RepositoryWatch>> = BTreeMap::new();
    for watch in watches {
        if !watch.needs_owner(now) || names.archived(None, Some(&watch.project_id)) {
            continue;
        }
        let Some(code) = watch.health_code else {
            continue;
        };
        let scope = match watch.repository.split_once('/') {
            _ if code == HealthCode::ConfigError => "token-file".into(),
            Some((owner, _)) if watch.credential_configured => format!("owner:{owner}"),
            _ => "anonymous".into(),
        };
        groups
            .entry(format!("ghwatch:{}:{scope}", code.as_str()))
            .or_default()
            .push(watch);
    }
    groups
        .into_iter()
        .filter_map(|(id, mut members)| {
            members.sort_by_key(|w| since(w));
            // The item takes the most urgent project among its watches.
            let lead = *members
                .iter()
                .min_by_key(|w| names.priority(None, Some(&w.project_id)))?;
            let code = lead.health_code?;
            let mut repositories: Vec<&str> = Vec::new();
            for member in &members {
                if !repositories.contains(&member.repository.as_str()) {
                    repositories.push(&member.repository);
                }
            }
            let subject = match repositories[..] {
                [one] => one.to_string(),
                _ => format!(
                    "{} repositories ({})",
                    repositories.len(),
                    repositories.join(", ")
                ),
            };
            let lacks_token = !lead.credential_configured
                && matches!(code, HealthCode::RateLimited | HealthCode::NoCredential);
            let reason = if lacks_token {
                "no GitHub token configured (see docs/artifacts.md)"
            } else {
                code.as_str()
            };
            let mut candidate = Candidate::new(id, "github_watch", since(members[0]));
            candidate.project_id = Some(&lead.project_id);
            candidate.item.stale = true;
            candidate.item.subject = Some(format!("{subject} · {reason}"));
            Some(candidate)
        })
        .collect()
}

/// Needs you lists what blocks an agent on the owner, then everything else, then finished
/// agents, as `kindGroup` in `src/ui/script-state.js` does.
fn kind_group(item: &Item) -> u8 {
    if item.blocking {
        0
    } else if item.kind == "finished" {
        2
    } else {
        1
    }
}

/// The queue the browser would show for these sources.
fn build_queue(sources: QueueSources) -> Queue {
    let QueueSources {
        overview,
        runs,
        mut questions,
        panes,
        hosts,
        artifacts,
        planning,
    } = sources;
    // Oldest first, and the later attention read of a run replaces the earlier one.
    let runs: Vec<RunSummary> = runs
        .into_iter()
        .map(|run| ((run.created_ms, run.id.clone()), run))
        .collect::<BTreeMap<_, _>>()
        .into_values()
        .collect();
    questions.questions.sort_by_key(|q| q.asked_ms);
    let data = artifacts.artifact_data;
    let run_of = |id: &str| runs.iter().find(|run| run.id == id);

    let mut candidates: Vec<Candidate> = planning
        .planning
        .maps
        .iter()
        .filter_map(map_candidate)
        .collect();

    let mut batches = HashSet::new();
    for question in questions.questions.iter().filter(|q| q.status.is_open()) {
        if let Some(batch) = &question.batch_id {
            if !batches.insert(batch) {
                continue;
            }
        }
        let waiting = match &question.batch_id {
            Some(batch) => questions.questions.iter().any(|other| {
                other.batch_id.as_ref() == Some(batch) && other.status == QuestionStatus::Waiting
            }),
            None => question.status == QuestionStatus::Waiting,
        };
        let mut candidate = Candidate::new(
            format!("q:{}", question.id),
            if waiting { "question" } else { "saved" },
            question.asked_ms,
        );
        candidate.run = run_of(&question.run_id);
        candidate.item.blocking = waiting;
        candidate.item.question_id = Some(question.id.clone());
        candidates.push(candidate);
    }

    candidates.extend(runs.iter().flat_map(run_candidates));
    candidates.extend(
        runs.iter()
            .filter_map(|run| blocked_candidate(run, &questions.questions)),
    );

    if let (Some(_), Some(outage)) = (&panes.error, &panes.outage) {
        if !outage.dismissed {
            let mut candidate = Candidate::new("host:local".into(), "host", outage.started_ms);
            candidate.item.host = Some(LOCAL_HOST.into());
            candidate.item.stale = true;
            candidate.item.subject = Some(format!(
                "Local host unreachable · {} affected",
                panes.affected_run_ids.len()
            ));
            candidates.push(candidate);
        }
    }
    for host in hosts.hosts.iter().filter(|h| h.warning) {
        let mut candidate = Candidate::new(
            format!("h:{}", host.id),
            "host",
            host.down_since_ms.unwrap_or(0),
        );
        candidate.item.host = Some(host.id.clone());
        candidate.item.stale = true;
        candidate.item.subject = Some(host_line(host));
        candidates.push(candidate);
    }

    for attention in data
        .attention
        .iter()
        .filter(|a| a.active && a.acknowledged_ms.is_none())
    {
        let title = data
            .artifacts
            .iter()
            .find(|a| a.id == attention.artifact_id)
            .map_or("PR", |a| &a.title);
        let mut candidate = Candidate::new(
            format!("artifact-attention:{}", attention.id),
            "artifact",
            attention.created_ms,
        );
        candidate.run = attention.run_id.as_deref().and_then(run_of);
        candidate.workstream_id = attention.workstream_id.as_deref();
        candidate.project_id = Some(&attention.project_id);
        candidate.item.subject = Some(format!("{} · {title}", attention.kind.replace('_', " ")));
        candidate.item.stale = attention.stale;
        candidates.push(candidate);
    }

    let names = Names::new(&overview);
    candidates.extend(watch_needs(&data.watches, &names, now_ms()));

    let mut items: Vec<Item> = candidates
        .into_iter()
        .filter_map(|candidate| {
            let Candidate {
                mut item,
                run,
                workstream_id,
                project_id,
                ack_version,
            } = candidate;
            let workstream = workstream_id.or(run.map(|r| r.workstream_id.as_str()));
            if item.kind != "host" {
                if run.is_some_and(|r| r.archived_ms.is_some())
                    || names.archived(workstream, project_id)
                {
                    return None;
                }
                let priority = names.priority(workstream, project_id);
                if !matches!(priority, Priority::Now | Priority::Next) {
                    return None;
                }
                item.priority = Some(priority);
            }
            if overview
                .queue_acks
                .get(&item.id)
                .is_some_and(|acked| *acked >= ack_version)
            {
                return None;
            }
            item.project = names.project_of(workstream, project_id);
            item.workstream = workstream.and_then(|id| names.workstream(id));
            if let Some(run) = run {
                item.run_id = Some(run.id.clone());
                item.run = Some(display_name(run));
                item.host = Some(run.host.clone());
                item.verification = Some(run.verification.state);
                item.stale |= overview.stale_runs.contains_key(&run.id);
            }
            Some(item)
        })
        .collect();
    items.sort_by_key(|item| {
        let rank = match item.priority {
            Some(Priority::Now) => 0,
            Some(_) => 1,
            None => 4,
        };
        (kind_group(item), rank, item.since_ms)
    });

    Queue {
        version: SCHEMA_VERSION,
        items,
        warnings: warnings(overview.ledger_error, &panes),
    }
}

fn age(since_ms: u64, now: u64) -> String {
    let seconds = now.saturating_sub(since_ms) / 1000;
    match seconds {
        0..90 => format!("{seconds}s"),
        90..5400 => format!("{}m", (seconds + 30) / 60),
        5400..172_800 => format!("{}h", (seconds + 1800) / 3600),
        _ => format!("{}d", (seconds + 43_200) / 86_400),
    }
}

fn kind_label(kind: &str) -> &str {
    match kind {
        "finished" => "Finished",
        "blocked" => "Agent blocked",
        "reported" => "Reported outcome",
        "control" => "Agent control",
        "question" => "Question",
        "saved" => "Answer saved",
        "trust" => "Trust dialog",
        "native" => "Native request",
        "uncertain" => "Delivery unknown",
        "host" => "Host warning",
        "artifact" => "PR attention",
        "map" => "Map",
        "github_watch" => "GitHub watch",
        other => other,
    }
}

fn scope(project: &Option<String>, workstream: &Option<String>) -> String {
    [project, workstream]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" / ")
}

fn evidence(verification: Option<VerificationState>, stale: bool) -> &'static str {
    if stale {
        return "stale";
    }
    match verification {
        Some(VerificationState::Verified) => "verified",
        Some(VerificationState::Gone) => "gone",
        Some(VerificationState::Reused) => "reused",
        Some(VerificationState::Unverified) => "unverified",
        Some(VerificationState::Unchecked) => "not checked",
        None => "",
    }
}

/// Columns padded to their widest cell. Control and invisible characters are replaced,
/// so a name read from a file cannot drive or disguise terminal output.
fn table<const N: usize>(header: [&str; N], rows: Vec<[String; N]>) -> String {
    let rows: Vec<[String; N]> = std::iter::once(header.map(str::to_owned))
        .chain(rows)
        .map(|row| row.map(|cell| cell.replace(invisible, " ")))
        .collect();
    let widths: [usize; N] = std::array::from_fn(|column| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .max()
            .unwrap_or(0)
    });
    rows.iter()
        .map(|row| {
            let line: String = row
                .iter()
                .zip(widths)
                .map(|(cell, width)| format!("{cell:width$}  "))
                .collect();
            line.trim_end().to_owned() + "\n"
        })
        .collect()
}

/// The queue as a terminal table.
pub fn queue_table(queue: &Queue) -> String {
    if queue.items.is_empty() {
        return "Nothing needs your attention.\n".into();
    }
    let now = now_ms();
    table(
        ["AGE", "KIND", "WHERE", "RUN", "HOST", "STATE", "SUBJECT"],
        queue
            .items
            .iter()
            .map(|item| {
                [
                    age(item.since_ms, now),
                    kind_label(item.kind).into(),
                    scope(&item.project, &item.workstream),
                    item.run.clone().unwrap_or_default(),
                    item.host.clone().unwrap_or_default(),
                    evidence(item.verification, item.stale).into(),
                    item.subject.clone().unwrap_or_default(),
                ]
            })
            .collect(),
    )
}

/// The run list as a terminal table.
pub fn runs_table(runs: &Runs) -> String {
    if runs.runs.is_empty() {
        return "No runs.\n".into();
    }
    let now = now_ms();
    table(
        [
            "AGE", "RUN", "STATUS", "STATE", "HOST", "WHERE", "CLI", "ID",
        ],
        runs.runs
            .iter()
            .map(|run| {
                [
                    age(run.created_ms, now),
                    run.name.clone(),
                    match (run.archived, run.archive_warnings.is_empty()) {
                        (false, _) => run.status.into(),
                        (true, true) => format!("{} (archived)", run.status),
                        (true, false) => format!("{} (archived with warnings)", run.status),
                    },
                    evidence(Some(run.verification), run.stale).into(),
                    run.host.clone(),
                    scope(&run.project, &run.workstream),
                    run.cli.clone(),
                    run.id.clone(),
                ]
            })
            .collect(),
    )
}

/// The work list as a terminal table, one row per run and target.
pub fn work_table(work: &Work) -> String {
    if work.items.is_empty() {
        return "No live run has reported a branch or pull request.\n".into();
    }
    let now = now_ms();
    table(
        ["WORK", "RUN", "EVIDENCE", "STATUS", "HOST", "WHERE", "ID"],
        work.items
            .iter()
            .flat_map(|item| {
                let targets = item
                    .targets
                    .iter()
                    .map(|target| match target {
                        Target::Branch { repository, branch } => format!("{repository}:{branch}"),
                        Target::PullRequest { repository, number } => {
                            format!("{repository}#{number}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                item.runs.iter().map(move |run| {
                    let evidence = run
                        .evidence
                        .iter()
                        .map(|e| {
                            let kind = match e.kind {
                                EvidenceKind::Claimed => "claimed",
                                EvidenceKind::Pushed => "pushed",
                                EvidenceKind::ReportedPullRequest => "reported PR",
                            };
                            format!("{kind} {}", age(e.ms, now))
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    [
                        targets.clone(),
                        run.name.clone(),
                        evidence,
                        run.status.into(),
                        run.host.clone(),
                        scope(&run.project, &run.workstream),
                        run.id.clone(),
                    ]
                })
            })
            .collect(),
    )
}

/// Print one JSON document, or the table with warnings on stderr.
pub fn present<T: Serialize>(
    value: &T,
    json: bool,
    table: impl FnOnce(&T) -> String,
    warnings: &[String],
) -> Result<()> {
    use std::io::Write;
    let text = if json {
        serde_json::to_string_pretty(value)? + "\n"
    } else {
        for warning in warnings {
            eprintln!("Warning: {warning}");
        }
        table(value)
    };
    // A pipe closed early (`drover runs | head`) is not a failure.
    match std::io::stdout().write_all(text.as_bytes()) {
        Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => bail!(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    /// The fixture `tests/browser/cli-read.test.mjs` loads into the browser.
    fn fixture() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/needs-you.json")).unwrap()
    }

    fn sources(fixture: &Value) -> QueueSources {
        let mut sources = fixture["sources"].clone();
        for run in sources["runs"].as_array_mut().unwrap() {
            let mut full = fixture["run_defaults"].clone();
            full.as_object_mut()
                .unwrap()
                .extend(run.as_object().unwrap().clone());
            *run = full;
        }
        serde_json::from_value(sources).unwrap()
    }

    #[test]
    fn the_queue_matches_the_order_the_browser_shows() {
        let fixture = fixture();
        let queue = build_queue(sources(&fixture));
        let ids: Vec<&str> = queue.items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(json!(ids), fixture["expected"]);
    }

    #[test]
    fn output_carries_no_question_or_provider_text_and_marks_stale_rows() {
        let queue = build_queue(sources(&fixture()));
        let printed = serde_json::to_string(&queue).unwrap() + &queue_table(&queue);
        assert!(!printed.contains("SECRET"), "{printed}");
        for item in &queue.items {
            let stale = matches!(item.kind, "host" | "github_watch") || item.id == "map:broken";
            assert_eq!(item.stale, stale, "{}", item.id);
        }
    }

    #[test]
    fn a_runs_later_read_replaces_its_earlier_one() {
        let mut fixture = fixture();
        let runs = fixture["sources"]["runs"].as_array_mut().unwrap();
        let mut reread = runs[0].clone();
        reread["completion_problem"] = json!(true);
        runs.push(reread);
        let queue = build_queue(sources(&fixture));
        assert!(queue.items.iter().any(|item| item.id == "t:done"));
        assert!(!queue.items.iter().any(|item| item.id == "fin:done"));
    }

    #[test]
    fn a_name_cannot_drive_the_terminal() {
        let printed = table(["RUN"], vec![["a\u{1b}[2J\n\u{202e}b".into()]]);
        assert_eq!(printed, "RUN\na [2J  b\n");
    }
}
