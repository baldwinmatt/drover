---
name: work-next-ticket
description: Build the next unblocked Drover build ticket (frontier slice) from the local Markdown tracker.
disable-model-invocation: true
---

Carry out `docs/agents/work-next-ticket.md` from step 1 through its report. That file is the procedure; follow it as written.

Report status to Drover with the `report-status` skill when it is available (`doing: ... | next: ... | blocked: ...`): at the start, at each milestone (a slice committed, gates run), when you are blocked (add `drover_ask_question` when the owner can unblock you), and at completion (`completed=true`, with `completion_outcome` only as that skill says).
