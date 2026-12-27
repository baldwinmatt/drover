# Priority gates and orders the attention queue

The attention queue is ordered by kind group, then priority, then age (oldest first), and only items at priority `next` or higher appear. The groups are: what blocks an agent on the owner, then problems and other items, then finished agents. A blocked agent spends time until the owner acts and a finished one does not, so a finished agent in a `now` workstream ranks below a question in a `next` one. Workstreams and projects each carry a priority (`now`, `next`, `later`, `parked`; raised or lowered with `+`/`-`). An item inherits its workstream's priority, and one counted map item inherits its project's. Items below `next` stay on their workstream or project but never enter the queue.

This replaces the original by-type ordering (approvals, then questions, decisions, PRs and host warnings, each by nearest deadline, then age), which was recorded in the 0.1.0 planning ticket "What goes to the top of the attention queue?". The owner decides what matters by ranking the work, so one setting controls both what interrupts them and in what order. The by-type ordering ranked an approval in a parked workstream above a PR in the one they are focused on.

A map contributes one item for its full frontier, including direct owner decisions, and opens the map. Its age starts when a verified frontier becomes nonempty, survives membership and priority changes and source failures, and resets only after a verified empty frontier. An unavailable source replaces actionability with one map-source problem at the retained age; archived projects suppress the item, and restoration recomputes admission.

## Considered options

- **Type first, then deadline, then age** (the original ticket 08 rule). Rejected: it ignores which work the owner is focused on and cannot silence low-priority work. The three kind groups keep the priority gate, so parked work still cannot interrupt.
- **Priority as a sort key only, with nothing hidden.** Rejected: a parked workstream would still interrupt whenever it has nothing older competing for the top.

## Consequences

- Type decides only the group. Within one group and priority, only age decides, and a nearest-deadline rule no longer applies.
- Host warnings belong to no workstream or project, so they have no priority to inherit. They are not gated, and they sort after the prioritised items of their group until a rule is decided.
- Raising a workstream's priority can make held-back items appear at once.
