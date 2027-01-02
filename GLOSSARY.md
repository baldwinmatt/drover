# Drover

Drover tracks a developer’s coding-agent work and the results it produces.

## Language

**Project**  
A durable grouping for related development work.

**Workstream**  
A unit of activity within one project, such as a feature or investigation. A workstream can contain multiple agent runs.

**Agent run**  
Drover's record of an agent launched or adopted into a workstream. Its history (id, workstream, kind, status changes) is durable in the ledger; its live identity (native session, pane, terminal, working directory, launch spec, host) is machine state and may be lost. A run can continue across verified resumes, and an exited run is reopened when its conversation is resumed in its own pane outside Drover. In a pane Drover owns, a run is one conversation, not one pane: see **Replaced run**.

**Adopted run**  
An agent run created from a pane that was already running, or by replacing a run whose conversation was cleared (see **Replaced run**). It reports through Drover's MCP tools only when the **Standing entry** is installed, and it offers controls only where its own process proof exists.

**Standing entry**  
The `drover` MCP server in Claude Code's user configuration. It names no run: the hub resolves the run of the calling session's pane on every call.

**Replaced run**  
A Claude Code run whose pane, terminal and CLI still match but whose pane now reports a new conversation id (the owner ran `/clear` or started a new conversation). Drover archives it itself, without the **Archive warning** flow or any owner confirmation, and adopts the new conversation as a new run in the same workstream and kind, linked both ways (`replaced_by` and `replaces`), in one saved change. A confirmed Resume of the archived run drops its `replaced_by`. Open questions, approvals and ticket claims stay recorded on the archived run, and a replacement of a map-ticket run keeps its ticket source without the claim, and a **Build commander**'s replacement stays the map's commander; no map is edited. That conversation can never resume, so nothing is asked.

**Priority**  
An owner-set rank (now, next, later, parked) on a workstream or project that gates and orders the attention queue. Items below next stay out of the queue.

**Rank**  
An item's position among the unarchived projects, or the unarchived workstreams of one project, that share its priority. Projects and workstreams list by priority, then rank. Moving an item up or down swaps it with its nearest ranked neighbour in the same priority bucket; changing bucket means changing priority. Rank orders lists only: the attention queue ignores it.

**Slug**  
A short, editable, readable reference for a project or workstream, separate from its friendly name and its permanent identity.

**Agent kind**  
An owner-chosen role for an agent run (review, research, implementation, grilling, design, or none) that derives its default name.

**Workflow**  
A project-scoped template for starting agent runs with reusable instructions and optional launch defaults.

**Attention queue**  
The owner's view of items awaiting a response or acknowledgment. Items that block an agent on the owner come first and finished agents last; priority, then age, orders each group.

**Agent question**  
A structured request for owner input associated with an agent run. The run can retrieve the answer by question ID, or withdraw the question while it is unanswered.

**Owner prompt**  
A follow-up instruction the owner sends to an existing agent run. It waits in that run's queue until the run is idle, and only the owner can originate one.

**Agent message**  
A message one agent run sends to another. It waits in the same queue as owner prompts, behind them, and carries no owner authority.

**Wait**  
An agent run's request to be woken once, when another run finishes, a pull request's required checks settle or a deadline passes.

**Work claim**  
A live run's advisory statement that it is working on a branch or pull request. It blocks nothing and ends when the run releases it, exits or is archived.

**Build commander**  
An agent run that drives one map: it dispatches a run per ticket, reviews what each produces and lands what passes on a local branch.

**Native approval**  
A CLI-issued request for a decision on a pending agent action.

**Hub**  
The Drover instance that owns shared state and coordinates owner actions across execution hosts.

**Spoke**  
The Drover instance on a managed remote execution host that connects its local agent runs to the hub.

**Map**  
A planning record owned by one project that names a destination and tracks the decision tickets needed to reach it.  
_Avoid_: Wayfinder map

**Needs you**  
The UI name for the attention queue. It lives in the top strip and the Needs you page, not in the rail (the rail only marks workstreams that have items). The strip, the page and the tab title (`Drover (n)`) count only items you have not acknowledged; the Needs you page lists acknowledged items and items hidden below Next in collapsed groups. A **Finished** item (an agent that reported success and is not archived) joins it until you acknowledge it, resume or archive the run.

**Ack**  
Takes one attention item out of the queue without clearing its cause. The item leaves every Needs you list and count, and returns if it recurs with a newer version. A GitHub watch item covers several watches and returns only once every watch failing at the ack has recovered and others still fail. Stored as `queue_acks` in the state file; `POST /api/attention/ack` with `{item_id, version}`.

**Execution host**  
A machine where agent runs execute: the hub's own machine (host `local`) or a remote machine managed through a spoke over SSH.

**Ledger**  
The append-only `ledger.jsonl` history of owner-visible events. It feeds history and recovery, and with the registry it is the durable record; `state.json` remains authoritative for current work but is disposable. It is never rewritten: deleting a history entry appends a tombstone that hides the entry from readers, history and `recover --ledger`, and the entry's text stays on disk (delete hides; it never erases).

**Owner data**  
The files the owner authors or the settings dialog edits: connection configuration, behaviour settings and the registry. Losing them loses the owner's choices.

**Registry**  
The owner's organisation of work: projects, workstreams and workflows, kept apart from the machine's record of current events.

**Machine state**  
What Drover remembers about current events on one machine. It can be deleted and rebuilt, at the cost of current work records.

**Frontier**  
The open, unblocked, unclaimed decision tickets on a map.

**Artifact**  
A work product or reference tracked in Drover, such as a document, pull request, or ticket. An attachment associates an artifact with related work.

**PR handoff**  
An agent's explicit request for the owner to take over a pull request.

**Attachment**  
The association of an artifact with a project, workstream or run.

**Ticket**  
A decision or work item listed on a map. **Dispatch** starts a run for a frontier ticket; a **claim** marks the ticket as taken so no other writer dispatches it.

**Document run**  
An agent run seeded from an attached document, link or pull request, which reads it and asks the owner for direction.

**Archive**  
One explicit owner action for a run, workstream or project that hides it from the default lists. It changes Drover's records only: it never sends input, exits or closes a pane, or releases or edits a map ticket. Anything it leaves behind (a live pane, an unverifiable process, an unfinished run, open questions, approvals, uncertain input, a held ticket claim) is an **Archive warning**, listed and confirmed in the same action; none is a refusal. **Restore** reverses it and brings the warnings back.

**Archive warning**  
A fixed-code item Archive lists before it changes anything, with what is left behind. The owner confirms the whole list at once. Every confirmed warning is recorded on the run and in the ledger.

**Archived unverified**  
The state of a run archived with an unverified-process **Archive warning** (`target_changed`, `session_unreachable`, `spoke_unreachable`, `host_unreachable`, `live_pane` or `pane_identity_unclear`). It is not a separate action: the owner confirmed in the one Archive action that a process may still be running, a banner stays on the run, and **Restore** brings the warning back.

**Detach**  
An explicit owner action that permanently stops tracking a map and keeps its source file. Runs and history that referred to the map are kept, and re-registering the same source starts clean. Unlike **Archive**, it cannot be restored.
