//! Attributed outcomes, persisted independently in JSONL. The only agent text
//! kept is the `doing`, `next` and `blocked` parts of a status report.
use crate::state::{now_ms, StateData, StatusParts};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LedgerEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_close: Option<crate::auto_close::Decision>,
    #[serde(default)]
    pub push: Option<PushProvenance>,
    pub id: String,
    pub at_ms: u64,
    pub kind: String,
    pub actor: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub workstream_id: Option<String>,
    pub workstream_name: Option<String>,
    pub run_id: Option<String>,
    #[serde(default)]
    pub run_name: Option<String>,
    #[serde(default)]
    pub agent_kind: Option<crate::state::AgentKind>,
    pub artifact_id: Option<String>,
    pub reference: Option<String>,
    pub outcome: Option<String>,
    /// Set on `status_reported` only, so History can show what each report said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_parts: Option<Box<StatusParts>>,
}
/// Appended when the owner deletes a history entry. The ledger is never
/// rewritten: readers hide every event whose id a tombstone names.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Tombstone {
    pub deleted: String,
    pub at_ms: u64,
}
/// The deleted event id, if `line` is a tombstone record.
pub(crate) fn tombstone_of(line: &[u8]) -> Option<String> {
    #[cfg(test)]
    TOMBSTONE_PARSES.with(|n| n.set(n.get() + 1));
    serde_json::from_slice::<Tombstone>(line)
        .ok()
        .map(|t| t.deleted)
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushProvenance {
    pub report_id: String,
    pub repository: String,
    pub reference: String,
    pub sha: Option<String>,
}
struct EventContext<'a> {
    ws: Option<&'a str>,
    project: Option<&'a str>,
    run: Option<&'a str>,
    artifact: Option<&'a str>,
}
fn event(
    data: &StateData,
    kind: &str,
    actor: &str,
    context: EventContext<'_>,
    outcome: Option<String>,
) -> LedgerEvent {
    let EventContext {
        ws,
        project,
        run,
        artifact,
    } = context;
    let outcome = outcome.or_else(|| {
        artifact
            .and_then(|id| data.artifact_data.artifacts.iter().find(|a| a.id == id))
            .filter(|a| {
                matches!(
                    a.identity,
                    crate::artifacts::ArtifactIdentity::UnresolvedFile { .. }
                )
            })
            .map(|_| "identity_unverified".into())
    });
    let w = ws.and_then(|id| data.workstreams.iter().find(|w| w.id == id));
    let p = project
        .or_else(|| w.map(|w| w.project_id.as_str()))
        .and_then(|id| data.projects.iter().find(|p| p.id == id));
    LedgerEvent {
        auto_close: None,
        push: None,
        id: format!("event_{}", crate::random_hex(12)),
        at_ms: now_ms(),
        kind: kind.into(),
        actor: actor.into(),
        project_id: p.map(|p| p.id.clone()),
        project_name: p.map(|p| p.name.clone()),
        workstream_id: w.map(|w| w.id.clone()),
        workstream_name: w.map(|w| w.name.clone()),
        run_id: run.map(str::to_string),
        run_name: run
            .and_then(|id| data.runs.iter().find(|r| r.id == id))
            .map(|r| r.display_name()),
        agent_kind: run
            .and_then(|id| data.runs.iter().find(|r| r.id == id))
            .map(|r| r.agent_kind),
        artifact_id: artifact.map(str::to_string),
        reference: artifact
            .and_then(|id| data.artifact_data.artifacts.iter().find(|a| a.id == id))
            .map(|a| a.identity.ledger_reference()),
        outcome,
        status_parts: None,
    }
}
/// Compare durable domain values, never serialization of private run records.
pub fn changes(old: &StateData, new: &StateData) -> Vec<LedgerEvent> {
    let mut out = vec![];
    for host in &new.hosts {
        if host.spoke_id.is_some()
            && old.hosts.iter().any(|previous| {
                previous.id == host.id
                    && previous.spoke_id.is_some()
                    && previous.spoke_id != host.spoke_id
            })
        {
            out.push(event(
                new,
                "host_rebound",
                "owner",
                EventContext {
                    ws: None,
                    project: None,
                    run: None,
                    artifact: None,
                },
                Some(host.id.clone()),
            ));
        }
    }
    // A deleted Herdr workspace was recreated and rebound; the old ID is recorded.
    for binding in &new.herdr_workspaces {
        if let Some(previous) = old.herdr_workspaces.iter().find(|b| b.key == binding.key) {
            // Herdr may hand the freed ID to the new workspace, so the token decides.
            if previous.token != binding.token {
                out.push(event(
                    new,
                    "workspace_recreated",
                    "drover",
                    EventContext {
                        ws: Some(&binding.key.workstream_id),
                        project: Some(&binding.key.project_id),
                        run: None,
                        artifact: None,
                    },
                    Some(format!(
                        "{} replaced absent {}",
                        binding.workspace_id, previous.workspace_id
                    )),
                ));
            }
        }
    }
    // Deletion history retains identifiers and fixed labels, never deleted private payloads.
    for r in old
        .runs
        .iter()
        .filter(|r| !new.runs.iter().any(|n| n.id == r.id))
    {
        let w = old.workstreams.iter().find(|w| w.id == r.workstream_id);
        let mut e = event(
            new,
            "run_deleted",
            "owner",
            EventContext {
                ws: Some(&r.workstream_id),
                project: w.map(|w| w.project_id.as_str()),
                run: Some(&r.id),
                artifact: None,
            },
            None,
        );
        e.workstream_id = Some(r.workstream_id.clone());
        e.project_id = w.map(|w| w.project_id.clone());
        out.push(e);
    }
    for w in old
        .workstreams
        .iter()
        .filter(|w| !new.workstreams.iter().any(|n| n.id == w.id))
    {
        let mut e = event(
            new,
            "workstream_deleted",
            "owner",
            EventContext {
                ws: None,
                project: Some(&w.project_id),
                run: None,
                artifact: None,
            },
            None,
        );
        e.workstream_id = Some(w.id.clone());
        e.project_id = Some(w.project_id.clone());
        out.push(e);
    }
    for p in old
        .projects
        .iter()
        .filter(|p| !new.projects.iter().any(|n| n.id == p.id))
    {
        let mut e = event(
            new,
            "project_deleted",
            "owner",
            EventContext {
                ws: None,
                project: None,
                run: None,
                artifact: None,
            },
            None,
        );
        e.project_id = Some(p.id.clone());
        out.push(e);
    }

    for p in &new.projects {
        match old.projects.iter().find(|o| o.id == p.id) {
            None => out.push(event(
                new,
                "project_created",
                "owner",
                EventContext {
                    ws: None,
                    project: Some(&p.id),
                    run: None,
                    artifact: None,
                },
                None,
            )),
            Some(o) if o.priority != p.priority => out.push(event(
                new,
                "priority_changed",
                "owner",
                EventContext {
                    ws: None,
                    project: Some(&p.id),
                    run: None,
                    artifact: None,
                },
                Some(format!("{:?}", p.priority).to_lowercase()),
            )),
            _ => {}
        }
    }
    for p in &new.projects {
        if old
            .projects
            .iter()
            .find(|o| o.id == p.id)
            .is_some_and(|o| o.archive != p.archive)
        {
            out.push(event(
                new,
                if p.archive.is_some() {
                    "project_archived"
                } else {
                    "project_restored"
                },
                "owner",
                EventContext {
                    ws: None,
                    project: Some(&p.id),
                    run: None,
                    artifact: None,
                },
                p.archive.as_ref().map(|a| a.action_id.clone()),
            ));
        }
    }
    for w in &new.workstreams {
        if old
            .workstreams
            .iter()
            .find(|o| o.id == w.id)
            .is_some_and(|o| o.archive != w.archive)
        {
            out.push(event(
                new,
                if w.archive.is_some() {
                    "workstream_archived"
                } else {
                    "workstream_restored"
                },
                "owner",
                EventContext {
                    ws: Some(&w.id),
                    project: None,
                    run: None,
                    artifact: None,
                },
                w.archive.as_ref().map(|a| a.action_id.clone()),
            ));
        }
        match old.workstreams.iter().find(|o| o.id == w.id) {
            None => out.push(event(
                new,
                "workstream_created",
                "owner",
                EventContext {
                    ws: Some(&w.id),
                    project: None,
                    run: None,
                    artifact: None,
                },
                None,
            )),
            Some(o) if o.priority != w.priority => out.push(event(
                new,
                "priority_changed",
                "owner",
                EventContext {
                    ws: Some(&w.id),
                    project: None,
                    run: None,
                    artifact: None,
                },
                Some(format!("{:?}", w.priority).to_lowercase()),
            )),
            _ => {}
        }
    }
    for m in &new.planning.maps {
        let previous = old.planning.maps.iter().find(|x| x.id == m.id);
        if previous.is_none() {
            let mut e = event(
                new,
                "map_registered",
                "owner",
                EventContext {
                    ws: None,
                    project: Some(&m.project_id),
                    run: None,
                    artifact: None,
                },
                Some(m.id.clone()),
            );
            e.reference = Some(format!(
                "{}:{}",
                m.source.host,
                std::path::Path::new(&m.source.checkout)
                    .join(&m.source.path)
                    .display()
            ));
            out.push(e);
        }
        if previous.is_some_and(|p| p.archive.is_some() != m.archive.is_some()) {
            out.push(event(
                new,
                if m.archive.is_some() {
                    "map_archived"
                } else {
                    "map_restored"
                },
                "owner",
                EventContext {
                    ws: None,
                    project: Some(&m.project_id),
                    run: None,
                    artifact: None,
                },
                Some(m.id.clone()),
            ));
        }
        if let Some(snapshot) = &m.snapshot {
            for t in &snapshot.tickets {
                let before = previous
                    .and_then(|m| m.snapshot.as_ref())
                    .and_then(|s| s.tickets.iter().find(|p| p.number == t.number));
                if t.owner_decision
                    && t.status == "resolved"
                    && before.is_some_and(|p| p.status != "resolved")
                {
                    out.push(event(
                        new,
                        "map_decision",
                        "drover",
                        EventContext {
                            ws: None,
                            project: Some(&m.project_id),
                            run: None,
                            artifact: None,
                        },
                        Some(format!("{}:{}", m.id, t.number)),
                    ));
                }
            }
        }
    }
    for (id, detached) in &new.planning.detached {
        if !old.planning.detached.contains_key(id) {
            out.push(event(
                new,
                "map_detached",
                "owner",
                EventContext {
                    ws: None,
                    project: Some(&detached.project_id),
                    run: None,
                    artifact: None,
                },
                Some(id.clone()),
            ));
        }
    }
    let old_data = old;
    for r in &new.runs {
        let old = old.runs.iter().find(|o| o.id == r.id);
        let old_decisions = old.map(|r| r.auto_close.decisions.len()).unwrap_or(0);
        for decision in r.auto_close.decisions.iter().skip(old_decisions) {
            let mut entry = event(
                new,
                "auto_close",
                "drover",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some(format!("{:?}", decision.phase).to_lowercase()),
            );
            entry.at_ms = decision.at_ms;
            entry.auto_close = Some(decision.clone());
            out.push(entry);
        }
        if let (Some(before), Some(crate::planning::RunSource::Map { map_id, ticket, .. })) =
            (old, r.source_preview.as_ref().map(|p| &p.source))
        {
            if !before.claim_abandoned
                && r.claim_abandoned
                && new.planning.detached.contains_key(map_id)
            {
                out.push(event(
                    new,
                    "map_claim_released",
                    "owner",
                    EventContext {
                        ws: Some(&r.workstream_id),
                        project: None,
                        run: Some(&r.id),
                        artifact: None,
                    },
                    Some(format!("{map_id}:{ticket}")),
                ));
            }
        }
        // A run created by a replacement is covered by its one `run_replaced` event.
        if old.is_none() && r.replaces.is_none() {
            out.push(event(
                new,
                if r.adopted {
                    "run_adopted"
                } else {
                    "run_launched"
                },
                "owner",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some(format!("{:?}", r.status).to_lowercase()),
            ));
        }
        if old.is_some_and(|o| o.continuations.len() < r.continuations.len()) {
            out.push(event(
                new,
                "run_continuation",
                "owner",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                r.continuations.last().map(|a| {
                    match a.preview.action {
                        crate::continuation::Action::Resume => "resume",
                        crate::continuation::Action::LaunchAgain => "launch_again",
                    }
                    .into()
                }),
            ));
        }
        if old.is_some_and(|o| o.status != crate::state::RunStatus::Running)
            && r.status == crate::state::RunStatus::Running
            && crate::continuation::witness_matches(r)
        {
            out.push(event(
                new,
                "run_resumed",
                "drover",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                None,
            ));
        }
        if old.is_some_and(|o| o.agent_kind != r.agent_kind || o.custom_name != r.custom_name) {
            out.push(event(
                new,
                "run_named",
                "owner",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                None,
            ));
        }
        // One event per change of the reported gate, so a repeated identical report
        // writes nothing. Counts and a fixed gate name only.
        if let (Some(gate), Some(crate::planning::RunSource::Map { map_id, ticket, .. })) =
            (r.ticket_gate, r.source_preview.as_ref().map(|p| &p.source))
        {
            if old.is_none_or(|before| before.ticket_gate != r.ticket_gate) {
                out.push(event(
                    new,
                    crate::ticket_gates::EVENT_KIND,
                    "agent",
                    EventContext {
                        ws: Some(&r.workstream_id),
                        project: None,
                        run: Some(&r.id),
                        artifact: None,
                    },
                    Some(crate::ticket_gates::detail(map_id, *ticket, gate)),
                ));
            }
        }
        // A cleared conversation: one event covers the old run's archive and the
        // new run. Ids and conversation ids only, never pane contents.
        let replaced_now = old.is_some_and(|o| o.replaced_by != r.replaced_by);
        if let (true, Some(new_id)) = (replaced_now, r.replaced_by.as_deref()) {
            let successor = new.runs.iter().find(|n| n.id == new_id);
            out.push(event(
                new,
                "run_replaced",
                "drover",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some(format!(
                    "{} replaced by {new_id}; pane {}; conversation {} to {}",
                    r.id,
                    r.pane_id.as_deref().unwrap_or("none"),
                    r.agent_session.as_deref().unwrap_or("none"),
                    successor
                        .and_then(|n| n.agent_session.as_deref())
                        .unwrap_or("none"),
                )),
            ));
        }
        if !replaced_now && old.is_some_and(|o| o.archived_ms != r.archived_ms) {
            let unverified = r.archived_ms.and(new.unverified_archives.get(&r.id));
            out.push(event(
                new,
                if unverified.is_some() {
                    "run_archived_unverified"
                } else if r.archived_ms.is_some() {
                    "run_archived"
                } else {
                    "run_restored"
                },
                "owner",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                // Session names and the probe result only; never pane contents or prompts.
                {
                    let detail = |u: &crate::state::ArchiveOverrides| {
                        // Fixed codes first: what the owner overrode.
                        let codes = format!("overrides: {}", u.all_codes().join(","));
                        if u.kind.is_empty() {
                            codes
                        } else {
                            format!(
                                "{codes}; {}; recorded session {}; current target {}; probe: {}",
                                u.kind, u.recorded_session, u.current_target, u.probe
                            )
                        }
                    };
                    match (r.archived_ms, new.unverified_archives.get(&r.id)) {
                        (Some(_), Some(u)) => Some(detail(u)),
                        // Restore keeps the mark: the process may still be running.
                        (None, Some(u)) => Some(format!("still unverified; {}", detail(u))),
                        // A verified archive clears an earlier mark.
                        (Some(_), None) => {
                            old_data.unverified_archives.contains_key(&r.id).then(|| {
                                "verified archive; the unverified mark is cleared".to_string()
                            })
                        }
                        (None, None) => None,
                    }
                },
            ));
        }
        if old.is_some_and(|o| o.status != r.status) {
            out.push(event(
                new,
                "run_outcome",
                "drover",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some(format!("{:?}", r.status).to_lowercase()),
            ));
        }
        if let Some(preview) = &r.source_preview {
            let artifact = match &preview.source {
                crate::planning::RunSource::Document { artifact_id, .. } => {
                    Some(artifact_id.as_str())
                }
                _ => None,
            };
            // A replacement inherits its source; nobody dispatched it again.
            if old.is_none() && r.replaces.is_none() {
                out.push(event(
                    new,
                    match preview.source {
                        crate::planning::RunSource::Map { .. } => "map_dispatch",
                        crate::planning::RunSource::Document { .. } => "document_launch",
                        crate::planning::RunSource::Commander { .. } => "commander_launch",
                    },
                    "owner",
                    EventContext {
                        ws: Some(&r.workstream_id),
                        project: None,
                        run: Some(&r.id),
                        artifact,
                    },
                    Some("requested".into()),
                ));
            }
            if old.and_then(|o| o.source_stage) != r.source_stage
                && matches!(preview.source, crate::planning::RunSource::Map { .. })
            {
                out.push(event(
                    new,
                    "map_dispatch_outcome",
                    "drover",
                    EventContext {
                        ws: Some(&r.workstream_id),
                        project: None,
                        run: Some(&r.id),
                        artifact: None,
                    },
                    r.source_stage.map(|s| format!("{s:?}").to_lowercase()),
                ));
            }
            if artifact.is_some()
                && old.and_then(|o| o.reported_status.as_ref()) != r.reported_status.as_ref()
            {
                if let Some(status) = r.reported_status.as_ref().filter(|s| {
                    s.starts_with("Ready for instructions:")
                        || s.starts_with("Couldn't read document:")
                }) {
                    out.push(event(
                        new,
                        "document_read",
                        &format!("run:{}", r.id),
                        EventContext {
                            ws: Some(&r.workstream_id),
                            project: None,
                            run: Some(&r.id),
                            artifact,
                        },
                        Some(
                            if status.starts_with("Ready for instructions:") {
                                "read"
                            } else {
                                "unreadable"
                            }
                            .into(),
                        ),
                    ));
                }
            }
        }
        // A report can change only its parts. A new process drops the blocker
        // without reporting, which leaves `reported_ms` as it was. A Resume
        // that did not take puts the earlier report back, which is not news.
        let restored = old.is_some_and(|o| o.reported_status.is_none())
            && r.continuations
                .last()
                .is_some_and(|a| a.previous_reported_ms == r.reported_ms);
        if r.reported_status.is_some()
            && !restored
            && (old.and_then(|o| o.reported_status.as_ref()) != r.reported_status.as_ref()
                || old.is_some_and(|o| {
                    o.status_parts != r.status_parts && o.reported_ms != r.reported_ms
                }))
        {
            let mut reported = event(
                new,
                "status_reported",
                &format!("run:{}", r.id),
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                None,
            );
            reported.status_parts = r.status_parts.clone();
            out.push(reported);
        }
        if !r.delivery_acknowledgements.is_empty()
            && old.map(|previous| &previous.delivery_acknowledgements)
                != Some(&r.delivery_acknowledgements)
        {
            out.push(event(
                new,
                "input_uncertainty_acknowledged",
                "owner",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some("acknowledged; delivery remains unknown".into()),
            ));
        }
        if r.exited_approval_dismissed_ms.is_some()
            && old.is_some_and(|o| o.exited_approval_dismissed_ms != r.exited_approval_dismissed_ms)
        {
            out.push(event(
                new,
                "exited_approval_dismissed",
                "owner",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                None,
            ));
        }
        for attempt in &r.control_actions {
            if old.and_then(|o| {
                o.control_actions
                    .iter()
                    .find(|a| a.request_id == attempt.request_id)
            }) != Some(attempt)
            {
                out.push(event(
                    new,
                    "run_control",
                    "owner",
                    EventContext {
                        ws: Some(&r.workstream_id),
                        project: None,
                        run: Some(&r.id),
                        artifact: None,
                    },
                    Some(format!("{:?}:{:?}", attempt.action, attempt.outcome).to_lowercase()),
                ));
            }
        }
        if r.exited_ms.is_some() && old.is_some_and(|o| o.exited_ms.is_none()) {
            out.push(event(
                new,
                "agent_exited",
                "hub",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                None,
            ));
        }
        if let Some(closure) = &r.exit_closure {
            if old.and_then(|o| o.exit_closure.as_ref()) != Some(closure) {
                out.push(event(
                    new,
                    match closure.pane {
                        crate::state::PaneClose::Closing => "pane_close_attempted",
                        crate::state::PaneClose::Closed => "pane_closed",
                        crate::state::PaneClose::Failed => "pane_close_failed",
                    },
                    "hub",
                    EventContext {
                        ws: Some(&r.workstream_id),
                        project: None,
                        run: Some(&r.id),
                        artifact: None,
                    },
                    Some(closure.detail.clone()),
                ));
            }
        }
        if r.trust_decision.is_some()
            && old.and_then(|o| o.trust_decision.as_ref()) != r.trust_decision.as_ref()
        {
            out.push(event(
                new,
                "native_decision",
                "owner",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                r.trust_decision
                    .as_ref()
                    .map(|d| format!("{:?}", d.outcome).to_lowercase()),
            ));
        }
    }
    // Delivery history records identity, origin, transitions and a content
    // hash. The prompt body never leaves state.
    let previous_deliveries: std::collections::HashMap<&str, &crate::state::Delivery> = old
        .deliveries
        .iter()
        .map(|d| (d.request_id.as_str(), d))
        .collect();
    let runs_by_id: std::collections::HashMap<&str, &crate::state::Run> =
        new.runs.iter().map(|r| (r.id.as_str(), r)).collect();
    for d in &new.deliveries {
        let Some(r) = runs_by_id.get(d.run_id.as_str()).copied() else {
            continue;
        };
        let previous = previous_deliveries.get(d.request_id.as_str());
        if previous.is_some_and(|o| o.state == d.state && o.dismissed_ms == d.dismissed_ms) {
            continue;
        }
        let state = serde_json::to_value(d.state)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let origin = serde_json::to_value(d.origin)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let dismissed = if d.dismissed_ms.is_some() {
            "; dismissed"
        } else {
            ""
        };
        // Queueing is the author's act, dropping and dismissing the owner's;
        // every other transition is the hub's.
        let actor = if state == "dropped" || d.dismissed_ms.is_some() {
            "owner"
        } else if state == "queued" {
            origin.as_str()
        } else {
            "hub"
        };
        use crate::state::DeliveryOrigin;
        let kind = match d.origin {
            DeliveryOrigin::Owner => "owner_prompt",
            DeliveryOrigin::Agent => "agent_message",
            DeliveryOrigin::Event => "event_wake",
            DeliveryOrigin::Handoff => "handoff",
        };
        let mut e = event(
            new,
            kind,
            actor,
            EventContext {
                ws: Some(&r.workstream_id),
                project: None,
                run: Some(&r.id),
                artifact: None,
            },
            Some(format!("{state}{dismissed}; sha256:{}", d.content_hash)),
        );
        e.reference = Some(d.request_id.clone());
        out.push(e);
    }
    for q in &new.questions {
        let Some(r) = new.runs.iter().find(|r| r.id == q.run_id) else {
            continue;
        };
        let o = old.questions.iter().find(|o| o.id == q.id);
        if o.is_none() {
            out.push(event(
                new,
                "question_asked",
                &format!("run:{}", r.id),
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some(q.id.clone()),
            ));
        }
        if q.answer.is_some() && o.and_then(|o| o.answer.as_ref()).is_none() {
            out.push(event(
                new,
                "question_answered",
                "owner",
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some(q.id.clone()),
            ));
        }
        if o.is_some_and(|o| o.status != q.status) {
            use crate::state::QuestionStatus::{
                AnswerSaved, Delivered, Dismissed, Waiting, Withdrawn,
            };
            let (kind, actor) = match q.status {
                Delivered => ("answer_delivered", "drover"),
                Dismissed => ("question_dismissed", "owner"),
                Withdrawn => ("question_withdrawn", "agent"),
                Waiting | AnswerSaved => continue,
            };
            out.push(event(
                new,
                kind,
                actor,
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: None,
                },
                Some(q.id.clone()),
            ));
        }
    }
    for a in &new.artifact_data.attachments {
        if a.actor == "drover" {
            continue;
        }
        if old
            .artifact_data
            .attachments
            .iter()
            .find(|o| o.id == a.id)
            .is_some_and(|o| o.revision == a.revision)
        {
            continue;
        }
        if let Ok((p, w)) = a.scope.attribution(new) {
            out.push(event(
                new,
                if a.active {
                    "artifact_attached"
                } else {
                    "artifact_detached"
                },
                &a.actor,
                EventContext {
                    ws: w.as_deref(),
                    project: Some(&p),
                    run: None,
                    artifact: Some(&a.artifact_id),
                },
                None,
            ));
        }
    }
    for report in &new.artifact_data.reports {
        if old
            .artifact_data
            .reports
            .iter()
            .any(|o| o.id == report.id && o.run_id == report.run_id)
        {
            continue;
        }
        if let Some(r) = new.runs.iter().find(|r| r.id == report.run_id) {
            out.push(event(
                new,
                "artifact_reported",
                &format!("run:{}", r.id),
                EventContext {
                    ws: Some(&r.workstream_id),
                    project: None,
                    run: Some(&r.id),
                    artifact: Some(&report.artifact_id),
                },
                None,
            ));
        }
    }
    for a in &new.artifact_data.attention {
        let old = old.artifact_data.attention.iter().find(|o| o.id == a.id);
        if old.is_none() && (a.active || a.kind == "handoff") {
            out.push(event(
                new,
                if a.kind == "handoff" {
                    "pr_handoff"
                } else {
                    "github_attention"
                },
                if a.kind == "handoff" {
                    "agent"
                } else {
                    "github"
                },
                EventContext {
                    ws: a.workstream_id.as_deref(),
                    project: Some(&a.project_id),
                    run: a.run_id.as_deref(),
                    artifact: Some(&a.artifact_id),
                },
                Some(a.kind.clone()),
            ));
        }
        if a.acknowledged_ms.is_some() && old.and_then(|o| o.acknowledged_ms).is_none() {
            out.push(event(
                new,
                "attention_acknowledged",
                "owner",
                EventContext {
                    ws: a.workstream_id.as_deref(),
                    project: Some(&a.project_id),
                    run: a.run_id.as_deref(),
                    artifact: Some(&a.artifact_id),
                },
                Some(a.kind.clone()),
            ));
        }
    }
    for report in &new.push_reports {
        let previous = old.push_reports.iter().find(|p| p.id == report.id);
        let provenance = PushProvenance {
            report_id: report.id.clone(),
            repository: report.repository.clone(),
            reference: report.reference.clone(),
            sha: report.sha.clone(),
        };
        if previous.is_none() {
            let mut entry = event(
                new,
                "push_reported",
                &format!("run:{}", report.run_id),
                EventContext {
                    ws: Some(&report.workstream_id),
                    project: Some(&report.project_id),
                    run: Some(&report.run_id),
                    artifact: None,
                },
                None,
            );
            entry.reference = Some(match &report.sha {
                Some(sha) => format!("https://github.com/{}/commit/{sha}", report.repository),
                None => format!("https://github.com/{}", report.repository),
            });
            entry.push = Some(provenance.clone());
            out.push(entry);
        }
        for artifact in &report.evidence_artifacts {
            if previous.is_some_and(|p| p.evidence_artifacts.contains(artifact)) {
                continue;
            }
            let mut entry=event(new,"push_evidence","github",EventContext {ws:Some(&report.workstream_id),project:Some(&report.project_id),run:Some(&report.run_id),artifact:Some(artifact)},Some("Observed matching commit; pusher attribution comes only from the explicit report".into()));
            entry.push = Some(provenance.clone());
            out.push(entry);
        }
    }
    // Watch health is operational noise: it goes to the hub log, not the ledger
    // (`Store::save` logs it once the state is written; see `watch_health_log_events`).
    for a in &new.artifact_data.artifacts {
        let identity_changed = old
            .artifact_data
            .artifacts
            .iter()
            .find(|o| o.id == a.id)
            .is_some_and(|old| old.identity != a.identity || old.aliases != a.aliases);
        if identity_changed {
            for attachment in new
                .artifact_data
                .attachments
                .iter()
                .filter(|attachment| attachment.artifact_id == a.id && attachment.active)
            {
                if let Ok((project, workstream)) = attachment.scope.attribution(new) {
                    out.push(event(
                        new,
                        "artifact_identity_reconciled",
                        "drover",
                        EventContext {
                            ws: workstream.as_deref(),
                            project: Some(&project),
                            run: None,
                            artifact: Some(&a.id),
                        },
                        None,
                    ));
                }
            }
        }
        if let Some(current) = &a.github {
            if old
                .artifact_data
                .artifacts
                .iter()
                .find(|o| o.id == a.id)
                .and_then(|o| o.github.as_ref())
                .is_none_or(|previous| {
                    previous.state != current.state
                        || previous.approved_reviews.len() != current.approved_reviews.len()
                })
            {
                let scopes: Vec<_> = new
                    .artifact_data
                    .attachments
                    .iter()
                    .filter(|x| x.artifact_id == a.id && x.active)
                    .collect();
                for scope in scopes {
                    if let Ok((p, w)) = scope.scope.attribution(new) {
                        out.push(event(
                            new,
                            "github_observed",
                            "github",
                            EventContext {
                                ws: w.as_deref(),
                                project: Some(&p),
                                run: None,
                                artifact: Some(&a.id),
                            },
                            Some(format!(
                                "{}; approvals={}",
                                current.state,
                                current.approved_reviews.len()
                            )),
                        ));
                    }
                }
            }
        }
    }
    out
}

/// Inspect the descriptor after a nonblocking open; checking the path first is racy.
fn regular(mut options: std::fs::OpenOptions, path: &Path) -> Result<std::fs::File> {
    let file = options
        .custom_flags(libc::O_NONBLOCK)
        .mode(0o600)
        .open(path)?;
    anyhow::ensure!(file.metadata()?.is_file(), "ledger is not a regular file");
    Ok(file)
}

#[derive(Default)]
pub(crate) struct LedgerRead {
    /// Events not hidden by a tombstone.
    pub events: Vec<LedgerEvent>,
    pub skipped_records: usize,
    /// Every id a tombstone names, including ids with no surviving event.
    pub deleted: BTreeSet<String>,
}

fn log_skipped_record(line: &[u8], number: usize, error: &serde_json::Error) {
    use std::collections::HashSet;
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::sync::{LazyLock, Mutex};

    // Bound diagnostics in a long-lived hub even when a damaged ledger changes.
    static LOGGED: LazyLock<Mutex<HashSet<u64>>> = LazyLock::new(Mutex::default);
    let mut hasher = DefaultHasher::new();
    (number, line).hash(&mut hasher);
    let mut logged = LOGGED.lock().unwrap();
    if logged.len() < 1024 && logged.insert(hasher.finish()) {
        drop(logged);
        eprintln!("invalid ledger entry at line {number}: {error}; skipping and preserving");
    }
}

fn read_open(file: &mut std::fs::File) -> Result<LedgerRead> {
    file.rewind()?;
    let mut reader = BufReader::new(file);
    let mut result = LedgerRead::default();
    let mut line_number = 0;
    loop {
        let mut line = vec![];
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        line_number += 1;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        // Nearly every line is an event, so parse as one first; only a line
        // that is not an event is tried as a tombstone.
        match serde_json::from_slice(&line) {
            Ok(event) => result.events.push(event),
            Err(error) => {
                if let Some(id) = tombstone_of(&line) {
                    result.deleted.insert(id);
                    continue;
                }
                // A crash may tear a UTF-8 code point in the final record.
                // Decode each complete record independently so prior outcomes
                // survive.
                if !line.ends_with(b"\n") {
                    break;
                }
                result.skipped_records += 1;
                log_skipped_record(&line, line_number, &error);
            }
        }
    }
    Ok(result)
}

/// `read_open` with tombstoned events removed, for readers.
fn read_visible(file: &mut std::fs::File) -> Result<LedgerRead> {
    let mut read = read_open(file)?;
    read.events.retain(|e| !read.deleted.contains(&e.id));
    Ok(read)
}

fn open_existing(path: &Path) -> Result<Option<std::fs::File>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    match regular(options, path) {
        Ok(file) => Ok(Some(file)),
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

pub fn read(path: &Path) -> Result<Vec<LedgerEvent>> {
    Ok(read_with_count(path)?.events)
}

pub(crate) fn read_with_count(path: &Path) -> Result<LedgerRead> {
    Ok(read_if_present(path)?.unwrap_or_default())
}

/// The ledger as `read_with_count` reads it, or `None` when there is no ledger
/// file, decided by the same open as the read.
pub(crate) fn read_if_present(path: &Path) -> Result<Option<LedgerRead>> {
    #[cfg(test)]
    SCANS.with(|n| n.set(n.get() + 1));
    match open_existing(path)? {
        Some(mut file) => read_visible(&mut file).map(Some),
        None => Ok(None),
    }
}

pub(crate) fn contains(path: &Path, id: &str) -> Result<bool> {
    let Some(mut file) = open_existing(path)? else {
        return Ok(false);
    };
    // A plain id appears verbatim in its record, so lines without those bytes
    // skip the JSON parse. Ids that JSON would escape are always parsed.
    let plain = id
        .bytes()
        .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\');
    let needle = id.as_bytes();
    let mut reader = BufReader::new(&mut file);
    let mut line = vec![];
    while reader.read_until(b'\n', &mut line)? != 0 {
        let may_match = !plain || line.windows(needle.len().max(1)).any(|w| w == needle);
        if may_match && serde_json::from_slice::<LedgerEvent>(&line).is_ok_and(|e| e.id == id) {
            return Ok(true);
        }
        line.clear();
    }
    Ok(false)
}

/// Make the file end on a record boundary. Reads only the final line, found by
/// scanning backwards from the end, and syncs only if it changed the file.
fn repair_tail(file: &mut std::fs::File) -> Result<()> {
    use std::io::{Seek, SeekFrom};
    let len = file.seek(SeekFrom::End(0))?;
    if len == 0 {
        return Ok(());
    }
    let mut last = [0u8];
    file.seek(SeekFrom::Start(len - 1))?;
    file.read_exact(&mut last)?;
    if last[0] == b'\n' {
        return Ok(());
    }
    // Scan backwards in chunks for the newline that precedes the torn line.
    let mut begin = 0u64;
    let mut end = len;
    let mut chunk = vec![0u8; 8192];
    while end > 0 {
        let start = end.saturating_sub(chunk.len() as u64);
        let n = (end - start) as usize;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut chunk[..n])?;
        if let Some(i) = chunk[..n].iter().rposition(|b| *b == b'\n') {
            begin = start + i as u64 + 1;
            break;
        }
        end = start;
    }
    let mut tail = vec![0u8; (len - begin) as usize];
    file.seek(SeekFrom::Start(begin))?;
    file.read_exact(&mut tail)?;
    if serde_json::from_slice::<LedgerEvent>(&tail).is_ok() {
        file.write_all(b"\n")?;
    } else {
        file.set_len(begin)?;
    }
    file.sync_all()?;
    Ok(())
}

fn still_authoritative(file: &std::fs::File, path: &Path) -> Result<()> {
    let opened = file.metadata()?;
    let current = std::fs::metadata(path)?;
    anyhow::ensure!(
        current.is_file() && opened.dev() == current.dev() && opened.ino() == current.ino(),
        "ledger path changed during persistence; pending events are retained"
    );
    Ok(())
}
/// The same verified descriptor is used for repair, dedupe and append. A broken
/// ledger path leaves the state outbox intact instead of blocking owner actions.
pub fn flush(path: &Path, pending: &[LedgerEvent]) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).append(true).create(true);
    let mut file = regular(options, path)?;
    still_authoritative(&file, path)?;
    repair_tail(&mut file)?;
    let existing = read_open(&mut file)?;
    let mut ids: BTreeSet<_> = existing.events.into_iter().map(|e| e.id).collect();
    for event in pending {
        if !ids.insert(event.id.clone()) {
            continue;
        }
        let mut line = serde_json::to_vec(event)?;
        line.push(b'\n');
        file.write_all(&line)?;
    }
    file.sync_all()?;
    still_authoritative(&file, path)?;
    // Repeat this on retries too: a previous attempt may have created the
    // file and failed before its directory entry became durable.
    crate::sync_parent(path)
}

/// Append a tombstone for each id not already tombstoned. Never rewrites the
/// ledger: the file only grows. Returns once the records are on disk.
pub(crate) fn tombstone<'a>(path: &Path, ids: impl IntoIterator<Item = &'a String>) -> Result<()> {
    tombstone_unless(path, ids, None)
}

/// As `tombstone`, but when the caller already holds the ledger's tombstones in
/// `known`, trust them instead of re-reading the file. A stale `known` can only
/// cause a duplicate tombstone, which readers treat as idempotent. When every
/// id is already tombstoned nothing is appended and nothing is synced; whenever
/// a line is appended the file and its directory are synced as before.
pub(crate) fn tombstone_unless<'a>(
    path: &Path,
    ids: impl IntoIterator<Item = &'a String>,
    known: Option<&BTreeSet<String>>,
) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).append(true).create(true);
    let mut file = regular(options, path)?;
    still_authoritative(&file, path)?;
    repair_tail(&mut file)?;
    let on_disk;
    let known = match known {
        Some(known) => known,
        None => {
            on_disk = read_open(&mut file)?.deleted;
            &on_disk
        }
    };
    let mut added = BTreeSet::new();
    let mut appended = false;
    for id in ids {
        if known.contains(id) || !added.insert(id.clone()) {
            continue;
        }
        let mut line = serde_json::to_vec(&Tombstone {
            deleted: id.clone(),
            at_ms: now_ms(),
        })?;
        line.push(b'\n');
        file.write_all(&line)?;
        appended = true;
    }
    if !appended {
        return Ok(());
    }
    file.sync_all()?;
    still_authoritative(&file, path)?;
    crate::sync_parent(path)
}

#[cfg(test)]
thread_local! {
    /// Lines tried as a tombstone by `tombstone_of` on this thread.
    pub(crate) static TOMBSTONE_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Full ledger scans made by `read_with_count` on this thread.
    pub(crate) static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The ids the ledger at `path` has tombstoned.
pub(crate) fn tombstones(path: &Path) -> Result<BTreeSet<String>> {
    read_with_count(path).map(|read| read.deleted)
}

/// A watch's failure code is logged again only after this long, so a watch that
/// flaps between failing and healthy writes one failure and one recovery line per
/// window instead of one pair per poll.
const WATCH_LOG_REPEAT_MS: u64 = 15 * 60 * 1000;

/// In memory only: what the hub log already says about each watch.
#[derive(Default)]
pub(crate) struct WatchLogGate {
    failed_at: std::collections::BTreeMap<(String, &'static str), u64>,
    unrecovered: BTreeSet<String>,
}

impl WatchLogGate {
    /// Whether a transition to `code` (`ok` for a recovery) is written. A
    /// recovery is written only for a failure that was.
    fn admit(&mut self, watch_id: &str, code: &'static str, now_ms: u64) -> bool {
        if code == "ok" {
            return self.unrecovered.remove(watch_id);
        }
        self.failed_at
            .retain(|_, at| now_ms.saturating_sub(*at) < WATCH_LOG_REPEAT_MS);
        let key = (watch_id.to_owned(), code);
        if self.failed_at.contains_key(&key) {
            return false;
        }
        self.failed_at.insert(key, now_ms);
        self.unrecovered.insert(watch_id.to_owned());
        true
    }
}

/// One log event per watch health transition, with the fixed code (`ok` when the
/// watch recovered) and the project and watch IDs; never provider text. Transient
/// health is operational noise, so it goes to the hub log and not the ledger, and
/// the `gate` keeps a flapping watch from filling it.
pub(crate) fn watch_health_log_events<'a>(
    old: &StateData,
    new: &'a StateData,
    gate: &mut WatchLogGate,
    now_ms: u64,
) -> Vec<crate::log::Event<'a>> {
    use crate::log::{Event, Level};
    let mut events = Vec::new();
    for watch in &new.artifact_data.watches {
        let Some(previous) = old.artifact_data.watches.iter().find(|w| w.id == watch.id) else {
            continue;
        };
        if previous.health_code == watch.health_code {
            continue;
        }
        let (level, code) = match watch.health_code {
            Some(code) => (Level::Warn, code.as_str()),
            None => (Level::Info, "ok"),
        };
        if !gate.admit(&watch.id, code, now_ms) {
            continue;
        }
        events.push(
            Event::new(level, "github_watch_health")
                .code(code)
                .project(&watch.project_id)
                .watch(&watch.id),
        );
    }
    events
}

/// Run lifecycle steps in a saved change, each with its run ID and, where a
/// request caused it, that request's ID. Codes are fixed names only.
pub(crate) fn run_log_events<'a>(
    old: &StateData,
    new: &'a StateData,
) -> Vec<crate::log::Event<'a>> {
    use crate::log::{Event, Level};
    use crate::run_controls::{Action, Outcome};
    use crate::state::RunStatus;
    let before: std::collections::HashMap<&str, &crate::state::Run> =
        old.runs.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut events = Vec::new();
    for run in &new.runs {
        let previous = before.get(run.id.as_str());
        let mut push = |name, code: Option<&'static str>, action: Option<&'a str>| {
            let level = if code == Some("failed") {
                Level::Warn
            } else {
                Level::Info
            };
            let mut event = Event::new(level, name).run(&run.id).host(&run.host);
            if let Some(code) = code {
                event = event.code(code);
            }
            if let Some(action) = action {
                event = event.action(action);
            }
            events.push(event);
        };
        // What started the run: its workflow or source request, or the Launch
        // again on its predecessor.
        let launch_action = run
            .workflow_request_id
            .as_deref()
            .or(run.source_request_id.as_deref())
            .or_else(|| {
                let predecessor = run.predecessor_run_id.as_deref()?;
                new.runs
                    .iter()
                    .find(|r| r.id == predecessor)?
                    .continuations
                    .iter()
                    .rev()
                    .find(|a| a.preview.action == crate::continuation::Action::LaunchAgain)
                    .map(|a| a.request_id.as_str())
            });
        match previous {
            None => {
                let name = if run.adopted {
                    "run_adopted"
                } else {
                    "run_launched"
                };
                push(name, Some(run.status.code()), launch_action);
            }
            Some(previous) if previous.status != run.status => {
                // Only a change into or out of Launching was asked for: by the
                // latest resume, else by the launch.
                let asked = [previous.status, run.status].contains(&RunStatus::Launching);
                let cause = run
                    .continuations
                    .last()
                    .map(|a| a.request_id.as_str())
                    .or(launch_action);
                push(
                    "run_status",
                    Some(run.status.code()),
                    cause.filter(|_| asked),
                );
            }
            Some(_) => {}
        }
        if previous.is_some_and(|p| p.archived_ms.is_none()) && run.archived_ms.is_some() {
            push("run_archived", None, None);
        }
        if previous.is_some_and(|p| p.exited_ms.is_none()) && run.exited_ms.is_some() {
            let exit = run.control_actions.iter().rev().find(|a| {
                a.action == Action::Exit && (a.unsettled() || a.outcome == Outcome::Confirmed)
            });
            push("run_exited", None, exit.map(|a| a.request_id.as_str()));
        }
        let seen = previous.map_or(0, |p| p.continuations.len());
        for attempt in run.continuations.iter().skip(seen) {
            let code = match attempt.preview.action {
                crate::continuation::Action::Resume => "resume",
                crate::continuation::Action::LaunchAgain => "launch_again",
            };
            push("run_continued", Some(code), Some(&attempt.request_id));
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::{ArtifactReference, AttachmentScope};
    use crate::state::Store;
    #[test]
    fn malformed_complete_line_survives_flush_delete_history_and_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        for name in ["Two", "Three"] {
            s.create_project(name).unwrap();
        }
        let path = s.ledger_path();
        let bad = b"not JSON \xff\x00 preserve these bytes\r\n";
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(bad)
            .unwrap();
        s.set_workstream_priority(&w.id, crate::state::Priority::Now)
            .unwrap();
        let events = s.ledger_events().unwrap();
        assert!(events.iter().any(|e| e.kind == "priority_changed"));
        let id = events[0].id.clone();
        s.delete_ledger_event(&id).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.windows(bad.len()).any(|w| w == bad));
        let history = crate::history::read(&path, &s.history_deletions(), &p.id, &w.id);
        assert_eq!(history.status, crate::history::HistoryStatus::Incomplete);
        assert!(crate::recovery::recover(&path).unwrap().events > 0);
    }

    fn flapping_watch(secret: &str) -> (tempfile::TempDir, Store, Vec<(StateData, StateData)>) {
        use crate::github::{HealthCode, WatchCheck};
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        s.watch_repository(&p.id, "https://github.com/example/repo", "owner", true)
            .unwrap();
        let identity = s.data.artifact_data.watches[0].identity();
        let mut pairs = Vec::new();
        for _ in 0..10 {
            for check in [
                WatchCheck::failed(HealthCode::RateLimited),
                WatchCheck::healthy(),
            ] {
                let before = s.data.clone();
                s.apply_watch_check(&identity, check).unwrap();
                s.data.artifact_data.watches[0].error = Some(secret.into());
                pairs.push((before, s.data.clone()));
            }
        }
        (dir, s, pairs)
    }

    #[test]
    fn a_flapping_watch_writes_no_health_events_to_the_ledger() {
        let (_dir, s, _) = flapping_watch("PROVIDER_SECRET");
        let events = s.ledger_events().unwrap();
        let health = events
            .iter()
            .filter(|e| e.kind == "github_watch_health")
            .count();
        assert_eq!(health, 0, "ten rate_limited/ok flaps wrote ledger events");
    }

    #[test]
    fn a_flapping_watch_logs_one_fixed_code_line_per_failure_and_recovery_per_window_with_no_provider_text(
    ) {
        let secret = "HOSTILE_PROVIDER_BODY <script> token=abc";
        let (_dir, _s, pairs) = flapping_watch(secret);
        let log_dir = tempfile::tempdir().unwrap();
        let logger = crate::log::Logger::new(log_dir.path(), crate::log::MAX_BYTES);
        let mut gate = WatchLogGate::default();
        for (step, (old, new)) in pairs.iter().enumerate() {
            let now_ms = step as u64 * 60_000;
            for event in watch_health_log_events(old, new, &mut gate, now_ms) {
                logger.write(&event);
            }
        }
        let text = std::fs::read_to_string(log_dir.path().join(crate::log::FILE)).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let code = |c: &str| lines.iter().filter(|l| l["code"] == c).count();
        // Twenty minutes of one-minute polls cross one 15 minute window.
        assert_eq!(code("rate_limited"), 2, "{text}");
        assert_eq!(code("ok"), 2, "{text}");
        assert!(lines.iter().all(|l| l["event"] == "github_watch_health"));
        assert!(lines
            .iter()
            .all(|l| l["project_id"].is_string() && l["watch_id"].is_string()));
        assert!(
            !text.contains("HOSTILE") && !text.contains("example/repo"),
            "{text}"
        );
    }

    #[test]
    fn a_failed_save_logs_no_watch_health_and_its_retry_logs_it_once() {
        use crate::github::{HealthCode, WatchCheck};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        s.watch_repository(&p.id, "https://github.com/example/repo", "owner", true)
            .unwrap();
        let identity = s.data.artifact_data.watches[0].identity();
        crate::log::capture_start();
        // A directory in the way of the temporary file makes every save fail.
        let tmp = path.with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        assert!(s
            .apply_watch_check(&identity, WatchCheck::failed(HealthCode::RateLimited))
            .is_err());
        assert!(crate::log::captured().is_empty(), "a failed save logged");
        std::fs::remove_dir(tmp).unwrap();
        s.apply_watch_check(&identity, WatchCheck::failed(HealthCode::RateLimited))
            .unwrap();
        let lines = crate::log::captured();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["code"], "rate_limited");
    }

    #[test]
    fn an_old_github_watch_health_ledger_line_still_loads_and_shows() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let path = s.ledger_path();
        let old = format!(
            "{{\"id\":\"event_old_health\",\"at_ms\":1,\"kind\":\"github_watch_health\",\"actor\":\"github\",\"project_id\":\"{}\",\"project_name\":\"P\",\"workstream_id\":null,\"workstream_name\":null,\"run_id\":null,\"artifact_id\":null,\"reference\":null,\"outcome\":\"rate_limited\"}}\n",
            p.id
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(old.as_bytes())
            .unwrap();
        let read = read_with_count(&path).unwrap();
        assert_eq!(read.skipped_records, 0);
        assert!(read.events.iter().any(
            |e| e.kind == "github_watch_health" && e.outcome.as_deref() == Some("rate_limited")
        ));
        assert_eq!(
            s.ledger_events()
                .unwrap()
                .iter()
                .filter(|e| e.kind == "github_watch_health")
                .count(),
            1
        );
    }

    #[test]
    fn an_old_run_moved_ledger_line_still_loads_and_displays() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let path = s.ledger_path();
        let old = format!(
            "{{\"id\":\"event_old_move\",\"at_ms\":1,\"kind\":\"run_moved\",\"actor\":\"owner\",\"project_id\":\"{}\",\"project_name\":\"P\",\"workstream_id\":\"{}\",\"workstream_name\":\"W\",\"run_id\":\"run_x\",\"artifact_id\":null,\"reference\":null,\"outcome\":null}}\n",
            p.id, w.id
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(old.as_bytes())
            .unwrap();
        let read = read_with_count(&path).unwrap();
        assert_eq!(read.skipped_records, 0);
        assert!(read.events.iter().any(|e| e.kind == "run_moved"));
        let history = crate::history::read(&path, &s.history_deletions(), &p.id, &w.id);
        assert_eq!(history.status, crate::history::HistoryStatus::Ready);
        assert!(format!("{:?}", history.entries).contains("Run moved into this workstream"));
    }

    #[test]
    fn deleting_appends_a_tombstone_and_never_rewrites_the_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state.json");
        let mut s = Store::open(&state).unwrap();
        s.create_project("Secret").unwrap();
        let id = s.ledger_events().unwrap()[0].id.clone();
        let path = s.ledger_path();
        let before = std::fs::read(&path).unwrap();
        s.delete_ledger_event(&id).unwrap();
        let after = std::fs::read(&path).unwrap();
        assert!(after.starts_with(&before), "the ledger only grows");
        assert!(
            String::from_utf8_lossy(&after).contains("Secret"),
            "delete hides; it does not erase"
        );
        assert!(s.ledger_events().unwrap().is_empty());
        // Losing state.json cannot bring the entry back.
        std::fs::remove_file(&state).unwrap();
        let reopened = Store::open(&state).unwrap();
        assert!(reopened.ledger_events().unwrap().is_empty());
        let outline = crate::recovery::recover(&path).unwrap();
        assert_eq!(outline.events, 0);
        assert_eq!(outline.skipped_records, 0);
        assert!(outline.projects.is_empty());
        // Deleting twice is quiet and appends nothing.
        let mut again = reopened;
        again.delete_ledger_event(&id).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), after);
    }

    #[test]
    fn tombstoning_known_ids_appends_nothing_and_a_torn_tail_is_repaired_from_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        let id = "e1".to_string();
        tombstone(&path, [&id]).unwrap();
        let once = std::fs::read(&path).unwrap();
        tombstone(&path, [&id]).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), once);
        let known = BTreeSet::from([id.clone(), "e2".to_string()]);
        tombstone_unless(&path, [&id, &"e2".to_string()], Some(&known)).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), once);
        tombstone_unless(&path, [&"e3".to_string()], Some(&known)).unwrap();
        assert!(tombstones(&path).unwrap().contains("e3"));
        // A torn record longer than one scan chunk is truncated, earlier lines kept.
        let before = std::fs::read(&path).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(&vec![b'x'; 20_000]).unwrap();
        drop(f);
        tombstone(&path, [&"e4".to_string()]).unwrap();
        let after = std::fs::read(&path).unwrap();
        assert!(after.starts_with(&before));
        assert!(!after.contains(&b'x'));
        assert!(tombstones(&path).unwrap().contains("e4"));
    }

    #[test]
    fn each_event_line_is_parsed_once_and_only_other_lines_try_a_tombstone() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        for name in ["One", "Two", "Three", "Four"] {
            s.create_project(name).unwrap();
        }
        let path = s.ledger_path();
        let events = s.ledger_events().unwrap();
        assert!(events.len() >= 4);
        let gone = events[0].id.clone();
        tombstone(&path, [&gone]).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(b"not JSON\n").unwrap();
        drop(f);
        TOMBSTONE_PARSES.with(|n| n.set(0));
        let read = read_with_count(&path).unwrap();
        // Only the tombstone line and the bad line are tried as a tombstone;
        // none of the event lines is.
        assert_eq!(TOMBSTONE_PARSES.with(|n| n.get()), 2);
        assert!(read.deleted.contains(&gone));
        assert_eq!(read.events.len(), events.len() - 1);
        assert_eq!(read.skipped_records, 1);
    }

    #[test]
    fn a_torn_tail_still_stops_the_read_without_a_skip() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        s.create_project("One").unwrap();
        let path = s.ledger_path();
        let count = s.ledger_events().unwrap().len();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"id\":\"torn")
            .unwrap();
        TOMBSTONE_PARSES.with(|n| n.set(0));
        let read = read_with_count(&path).unwrap();
        assert_eq!(TOMBSTONE_PARSES.with(|n| n.get()), 1, "only the torn line");
        assert_eq!(read.events.len(), count);
        assert_eq!(read.skipped_records, 0);
        assert!(read.deleted.is_empty());
    }

    #[test]
    fn a_tombstone_that_appends_nothing_does_not_sync_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        let id = "e1".to_string();
        tombstone(&path, [&id]).unwrap();
        let once = std::fs::read(&path).unwrap();
        let known = BTreeSet::from([id.clone()]);
        {
            // A directory sync would fail; none is attempted when nothing is
            // appended, whether `known` came from the caller or the file.
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            tombstone(&path, [&id]).unwrap();
            tombstone_unless(&path, [&id], Some(&known)).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), once);
            // A delete that does append still syncs, and reports the failure.
            assert!(tombstone_unless(&path, [&"e2".to_string()], Some(&known)).is_err());
            assert!(tombstone(&path, [&"e3".to_string()]).is_err());
        }
        tombstone(&path, [&"e4".to_string()]).unwrap();
        assert!(tombstones(&path).unwrap().contains("e4"));
    }

    #[test]
    fn plain_open_adopts_legacy_deletions_once_and_open_full_scans_once() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state.json");
        let mut s = Store::open(&state).unwrap();
        s.create_project("Old").unwrap();
        let id = s.ledger_events().unwrap()[0].id.clone();
        drop(s);
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
        json["ledger_deleted"] = serde_json::json!([id]);
        std::fs::write(&state, serde_json::to_vec(&json).unwrap()).unwrap();
        let ledger = dir.path().join("ledger.jsonl");
        SCANS.with(|n| n.set(0));
        let s = Store::open(&state).unwrap();
        assert_eq!(SCANS.with(|n| n.get()), 1, "plain open scans once");
        assert!(s.ledger_events().unwrap().is_empty());
        drop(s);
        let tombstone_lines = |path: &Path| {
            std::fs::read_to_string(path)
                .unwrap()
                .lines()
                .filter(|l| l.contains("\"deleted\""))
                .count()
        };
        assert_eq!(tombstone_lines(&ledger), 1);
        let rewritten: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
        assert!(rewritten.get("ledger_deleted").is_none());
        // Reopening adopts nothing further.
        SCANS.with(|n| n.set(0));
        let s = Store::open(&state).unwrap();
        assert_eq!(SCANS.with(|n| n.get()), 1);
        assert!(s.ledger_events().unwrap().is_empty());
        assert_eq!(tombstone_lines(&ledger), 1);
    }

    #[test]
    fn legacy_ledger_deleted_ids_become_tombstones_once() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state.json");
        let mut s = Store::open(&state).unwrap();
        s.create_project("Old").unwrap();
        let id = s.ledger_events().unwrap()[0].id.clone();
        drop(s);
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
        json["ledger_deleted"] = serde_json::json!([id]);
        std::fs::write(&state, serde_json::to_vec(&json).unwrap()).unwrap();
        let ledger = dir.path().join("ledger.jsonl");
        SCANS.with(|n| n.set(0));
        let s = Store::open_full(&state, None, Some(ledger.clone())).unwrap();
        assert_eq!(SCANS.with(|n| n.get()), 1, "startup scans the ledger once");
        assert!(s.ledger_events().unwrap().is_empty());
        assert!(tombstones(&ledger).unwrap().contains(&id));
        let rewritten: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
        assert!(rewritten.get("ledger_deleted").is_none());
    }

    #[test]
    fn deleting_unknown_or_synthetic_ledger_ids_is_refused_without_tombstones() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        s.create_project("P").unwrap();
        for id in ["event_missing", "reports:123"] {
            assert!(s.delete_ledger_event(id).is_err());
            assert!(!s.history_deletions().contains(id));
        }
    }

    #[test]
    fn document_read_ledger_outcomes_never_copy_private_agent_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        s.configure_project(
            &p.id,
            Some("local".into()),
            [("local".into(), "/tmp".into())].into(),
        )
        .unwrap();
        s.planning_edit(|d| {
            d.planning
                .project_workstreams
                .insert(p.id.clone(), w.id.clone());
            Ok(())
        })
        .unwrap();
        let a = s
            .attach_artifact(
                AttachmentScope::Workstream(w.id.clone()),
                Some(ArtifactReference::Url {
                    url: "https://example.test/doc".into(),
                }),
                None,
                Some(crate::artifacts::ArtifactGroup::Doc),
                "Doc",
            )
            .unwrap();
        let attachment = s
            .data
            .artifact_data
            .attachments
            .iter()
            .find(|v| v.artifact_id == a.id)
            .unwrap();
        let preview = crate::planning::preview(
            &s.data,
            &crate::planning::SourceRequest::Document {
                attachment_id: attachment.id.clone(),
            },
            &crate::planning::SourceOptions::default(),
            "demo",
        )
        .unwrap();
        let (run, _) = s
            .create_source_run("private-document", &preview, "demo")
            .unwrap();
        for (text, outcome) in [
            ("Ready for instructions: PRIVATE_SUMMARY", "read"),
            ("Couldn't read document: PRIVATE_ERROR", "unreadable"),
        ] {
            s.report_status(&run.id, text).unwrap();
            let bytes = std::fs::read_to_string(s.ledger_path()).unwrap();
            assert!(!bytes.contains("PRIVATE_"));
            let events = s.ledger_events().unwrap();
            assert_eq!(
                events
                    .iter()
                    .rev()
                    .find(|e| e.kind == "document_read")
                    .unwrap()
                    .outcome
                    .as_deref(),
                Some(outcome)
            );
            let reopened = Store::open(&path).unwrap();
            assert_eq!(reopened.data.runs[0].reported_status.as_deref(), Some(text));
        }
    }

    #[test]
    fn status_events_keep_the_parts_of_each_report_and_not_its_message() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        let mut report = |message: &str, doing: Option<&str>| {
            let parts = doing.map(|doing| {
                Box::new(StatusParts {
                    doing: Some(doing.into()),
                    ..Default::default()
                })
            });
            s.report_status_with_gate(&r.id, message, false, None, None, parts)
                .unwrap();
            // Reports in one millisecond would be indistinguishable.
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        report("PRIVATE_MESSAGE", Some("tests"));
        report("PRIVATE_MESSAGE", Some("docs"));
        report("PRIVATE_MESSAGE", Some("docs"));
        report("PRIVATE_OTHER", None);
        let doing: Vec<_> = s
            .ledger_events()
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "status_reported")
            .map(|e| e.status_parts.and_then(|p| p.doing))
            .collect();
        assert_eq!(doing, [Some("tests".into()), Some("docs".into()), None]);
        let bytes = std::fs::read_to_string(s.ledger_path()).unwrap();
        assert!(!bytes.contains("PRIVATE_"));
    }

    #[test]
    fn adoption_is_one_attributed_adoption_event_not_a_launch() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let pane = crate::herdr::Pane {
            pane_id: "w1:p1".into(),
            workspace_id: None,
            tab_id: None,
            terminal_id: Some("terminal".into()),
            focused: false,
            agent_status: Some("idle".into()),
            agent: Some("claude".into()),
            agent_session: Some("conversation".into()),
            cwd: Some("/tmp".into()),
            state_change_seq: None,
            completion_seq: None,
        };
        let run = s.adopt_run(&w.id, "claude", "demo", &pane).unwrap();
        let events: Vec<_> = s
            .ledger_events()
            .unwrap()
            .into_iter()
            .filter(|e| e.run_id.as_ref() == Some(&run.id))
            .collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "run_adopted");
        assert_eq!(events[0].workstream_id.as_ref(), Some(&w.id));
    }
    #[test]
    fn outbox_survives_history_failure_replays_once_and_excludes_private_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let ledger = dir.path().join("ledger.jsonl");
        std::fs::create_dir(&ledger).unwrap();
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("Recovery project").unwrap();
        let w = s.create_workstream(&p.id, "Recovery workstream").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        s.report_status(&r.id, "PRIVATE_STATUS").unwrap();
        let q = s.ask_question(&r.id, "PRIVATE_QUESTION", &[]).unwrap();
        s.answer_question(&q.id, "PRIVATE_ANSWER").unwrap();
        let a = s
            .attach_artifact(
                AttachmentScope::Workstream(w.id.clone()),
                Some(ArtifactReference::Url {
                    url: "https://docs.example.test/read?token=PRIVATE_TOKEN#comments".into(),
                }),
                None,
                None,
                "Private document title",
            )
            .unwrap();
        assert!(!s.data.ledger_outbox.is_empty());
        assert!(s
            .data
            .ledger_error
            .as_deref()
            .unwrap()
            .contains("Ledger not recording"));
        let saved: StateData = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.ledger_error, s.data.ledger_error);
        drop(s);
        std::fs::remove_dir(&ledger).unwrap();
        let mut s = Store::open(&path).unwrap();
        assert_eq!(s.data.ledger_error, None);
        let events = s.ledger_events().unwrap();
        assert!(events.iter().any(|e| e.artifact_id.as_ref() == Some(&a.id)
            && e.reference.as_deref() == Some("https://docs.example.test/read")));
        let ids: BTreeSet<_> = events.iter().map(|e| e.id.clone()).collect();
        assert_eq!(ids.len(), events.len());
        let text = std::fs::read_to_string(&ledger).unwrap();
        for private in [
            "PRIVATE_STATUS",
            "PRIVATE_QUESTION",
            "PRIVATE_ANSWER",
            "PRIVATE_TOKEN",
            "Private document title",
        ] {
            assert!(!text.contains(private), "leaked {private}");
        }
        s.create_project("After replay").unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        let events = s.ledger_events().unwrap();
        assert_eq!(
            events.iter().map(|e| &e.id).collect::<BTreeSet<_>>().len(),
            events.len()
        );
        std::fs::remove_file(&ledger).unwrap();
        let s = Store::open(&path).unwrap();
        assert_eq!(s.data.artifact_data.artifacts[0].id, a.id);
        assert_eq!(
            s.data.questions[0].answer.as_deref(),
            Some("PRIVATE_ANSWER")
        );
    }
    #[test]
    fn partial_append_recovers_from_state_outbox_and_owner_deletion_stays_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        s.create_project("P").unwrap();
        let event = s.ledger_events().unwrap()[0].clone();
        let ledger = s.ledger_path();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&ledger)
            .unwrap()
            .write_all(b"{\"id\":\"unfinished")
            .unwrap();
        flush(&ledger, std::slice::from_ref(&event)).unwrap();
        assert_eq!(read(&ledger).unwrap().len(), 1);
        s.delete_ledger_event(&event.id).unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert!(s.ledger_events().unwrap().iter().all(|e| e.id != event.id));
    }
}

#[cfg(test)]
mod durability_tests {
    use super::*;
    #[test]
    fn flush_and_purge_return_real_directory_sync_errors_but_tolerate_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.jsonl");
        {
            let _fault = crate::DirectorySyncFault::inject(libc::EIO);
            assert!(flush(&path, &[]).is_err());
        }
        {
            let _fault = crate::DirectorySyncFault::inject(libc::ENOSYS);
            flush(&path, &[]).unwrap();
        }
    }
}
