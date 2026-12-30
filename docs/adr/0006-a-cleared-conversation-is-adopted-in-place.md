# A cleared conversation is adopted in place

Status: accepted (decided with the owner 2026-12-09; built December 2026). Amended 2026-12-29 (#118): a bridge follows its run's replacement. Amended 2026-12-30 (#122): an exact retry stays with the run that recorded it.

Drover ties a run to one verified conversation. When the conversation id in a pane changes, the run is marked "the pane now holds a different agent session" and loses its controls, which leaves stale runs behind when the owner runs `/clear` and reuses the pane.

## Decision

- When a local Claude Code pane keeps its recorded pane, terminal and CLI but reports a new conversation id, Drover archives the old run and adopts the new conversation in place: same workstream, same agent kind, linked to its predecessor.
- The old run is archived even with open questions, pending approvals or claims, because a cleared conversation can never answer or resume them. They stay visible on the archived run, claims are kept and listed, and nothing is resolved or released.
- A replacement of a map-ticket run keeps the run's source, so it is still a map-ticket run. It does not take the claim.
- Only Claude Code, only local, and only when the terminal is unchanged. Everything else keeps today's refusal.
- The replacement is one saved change and is idempotent.
- A Drover MCP bridge that still names a replaced run acts for the run the hub recorded as replacing it, and for no other. Questions, batches and waits it already made stay with their run, as does an exact retry (same ID and same payload) of a batch, message, artifact report or push report that run recorded; the same ID with another payload is new. A run resumed since it was replaced acts for itself.

## Considered options

- **Archive only when nothing is open.** Rejected: the blockers cannot clear once the conversation is gone.
- **A one-click action instead of automatic.** Rejected by the owner: the point is that nothing piles up.
- **Record a bridge's late reports on the cleared run and refuse its late questions.** The first rule; rejected (#118) because it left a launched session unable to reach the owner or claim work after `/clear`.
- **Cover Codex and OpenCode now.** Rejected: adoption supports only Claude Code, and a Codex `/new` keeps the old MCP bridge bound to the old run.

## Consequences

- "One run is one conversation" no longer holds across a pane reuse: a pane may carry a chain of runs.
- The new run is adopted, so native Exit needs its own process proof.
- A launched session's bridge outlives `/clear` and the hub cannot tell its conversations apart. Anything still running from the cleared conversation acts as the new run. The hub also cannot tell a retry from a new conversation sending the identical report under the identical ID, so that stays with the old run too.
