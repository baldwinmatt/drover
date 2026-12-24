//! Where each ticket of one map stands in its review loop, counted from the
//! ledger's `ticket_gate` events. A round is a review round of one run; a fix
//! report carries the round of the review it answers.

use crate::history::HistoryStatus;
use crate::ledger::LedgerEvent;
use crate::state::{TicketGate, TicketGateKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The ledger event kind this module counts.
pub const EVENT_KIND: &str = "ticket_gate";

/// The text a `ticket_gate` event carries in `outcome`.
pub fn detail(map_id: &str, ticket: u32, gate: TicketGate) -> String {
    let kind = serde_json::to_value(gate.gate)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    format!(
        "{map_id}:{ticket}:{kind}:round {}:issues {}",
        gate.round, gate.issues_found
    )
}

/// Read from the right, so a `:` in the map id cannot shift the fields.
fn parse(detail: &str) -> Option<(&str, u32, TicketGate)> {
    let mut fields = detail.rsplitn(5, ':');
    let issues_found = fields.next()?.strip_prefix("issues ")?.parse().ok()?;
    let round = fields.next()?.strip_prefix("round ")?.parse().ok()?;
    let gate = serde_json::from_value(fields.next()?.into()).ok()?;
    let ticket = fields.next()?.parse().ok()?;
    let gate = TicketGate {
        gate,
        round,
        issues_found,
    };
    gate.validate().ok()?;
    Some((fields.next()?, ticket, gate))
}

/// One ticket's totals over every run that reported on it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TicketCounts {
    pub ticket: u32,
    pub reviews: usize,
    /// The most issues each round reported, added up over the rounds.
    pub issues_found: u64,
    /// Rounds that reported `pass` or `pass_with_minors`.
    pub passes: usize,
    pub latest: TicketGateKind,
    /// True when a run skipped a round, so earlier reports are missing.
    pub incomplete: bool,
}

/// The reply for one map; `status` says whether the ledger could be read in full.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MapGates {
    pub status: HistoryStatus,
    pub message: Option<String>,
    pub tickets: Vec<TicketCounts>,
}

#[derive(Default)]
struct Round {
    issues_found: u32,
    passed: bool,
}

struct Ticket<'a> {
    rounds: BTreeMap<(&'a str, u32), Round>,
    latest: TicketGateKind,
}

/// Count `events` (ledger order, tombstoned entries removed) for one map.
pub fn summarize(
    events: &[LedgerEvent],
    skipped_records: usize,
    ledger_exists: bool,
    map_id: &str,
) -> MapGates {
    if !ledger_exists {
        return MapGates {
            status: HistoryStatus::Missing,
            message: Some("Review counts are unavailable because the ledger is missing.".into()),
            tickets: Vec::new(),
        };
    }
    let mut unreadable = skipped_records > 0;
    let mut tickets: BTreeMap<u32, Ticket> = BTreeMap::new();
    for event in events.iter().filter(|e| e.kind == EVENT_KIND) {
        let (Some(run_id), Some((event_map, number, gate))) = (
            event.run_id.as_deref(),
            event.outcome.as_deref().and_then(parse),
        ) else {
            unreadable = true;
            continue;
        };
        if event_map != map_id {
            continue;
        }
        let ticket = tickets.entry(number).or_insert_with(|| Ticket {
            rounds: BTreeMap::new(),
            latest: gate.gate,
        });
        ticket.latest = gate.gate;
        let round = ticket.rounds.entry((run_id, gate.round)).or_default();
        round.issues_found = round.issues_found.max(gate.issues_found);
        round.passed |= matches!(
            gate.gate,
            TicketGateKind::Pass | TicketGateKind::PassWithMinors
        );
    }
    MapGates {
        status: if unreadable {
            HistoryStatus::Incomplete
        } else {
            HistoryStatus::Ready
        },
        message: unreadable
            .then(|| "Some ledger entries could not be read, so review counts may be low.".into()),
        tickets: tickets
            .into_iter()
            .map(|(number, ticket)| {
                let mut highest: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
                for &(run_id, round) in ticket.rounds.keys() {
                    let (top, seen) = highest.entry(run_id).or_default();
                    *top = (*top).max(round);
                    *seen += 1;
                }
                TicketCounts {
                    ticket: number,
                    reviews: ticket.rounds.len(),
                    issues_found: ticket
                        .rounds
                        .values()
                        .map(|r| u64::from(r.issues_found))
                        .sum(),
                    passes: ticket.rounds.values().filter(|r| r.passed).count(),
                    latest: ticket.latest,
                    incomplete: highest.values().any(|(top, seen)| top != seen),
                }
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(run: &str, outcome: &str) -> LedgerEvent {
        serde_json::from_value(serde_json::json!({
            "id": "e", "at_ms": 1, "kind": EVENT_KIND, "actor": "agent", "run_id": run,
            "project_id": null, "project_name": null, "workstream_id": null,
            "workstream_name": null, "artifact_id": null, "reference": null,
            "outcome": outcome,
        }))
        .unwrap()
    }

    fn gate(run: &str, ticket: u32, gate: TicketGateKind, round: u32, issues: u32) -> LedgerEvent {
        let gate = TicketGate {
            gate,
            round,
            issues_found: issues,
        };
        event(run, &detail("map:a", ticket, gate))
    }

    #[test]
    fn rounds_count_once_however_many_reports_they_have() {
        use TicketGateKind::*;
        let events = [
            gate("r1", 3, Review, 1, 4),
            gate("r1", 3, Fix, 1, 4),
            gate("r1", 3, Review, 2, 1),
            gate("r1", 3, PassWithMinors, 2, 1),
            gate("r2", 3, Pass, 1, 0),
            gate("r1", 7, Blocked, 1, 2),
        ];
        let gates = summarize(&events, 0, true, "map:a");
        assert_eq!(gates.status, HistoryStatus::Ready);
        assert_eq!(
            gates.tickets[0],
            TicketCounts {
                ticket: 3,
                reviews: 3,
                issues_found: 5,
                passes: 2,
                latest: Pass,
                incomplete: false,
            }
        );
        assert_eq!(gates.tickets[1].passes, 0);
        assert!(summarize(&events, 0, true, "a").tickets.is_empty());
    }

    #[test]
    fn missing_rounds_and_unreadable_entries_are_marked() {
        let events = [gate("r1", 3, TicketGateKind::Pass, 2, 0)];
        assert!(summarize(&events, 0, true, "map:a").tickets[0].incomplete);
        for gates in [
            summarize(&events, 1, true, "map:a"),
            summarize(&[event("r1", "nonsense")], 0, true, "map:a"),
        ] {
            assert_eq!(gates.status, HistoryStatus::Incomplete);
            assert!(gates.message.is_some());
        }
        assert_eq!(
            summarize(&[], 0, false, "map:a").status,
            HistoryStatus::Missing
        );
    }
}
